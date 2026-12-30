//! EX-08 and EX-14: the judge for an agent proposal. One vote from the
//! owner-selected quality judge decides a new memory: 0.70 or above goes live,
//! 0.50 to 0.70 goes live at lower confidence (ranked lower and rechecked by
//! the daily promotion audit), anything lower is rejected. A correction gets
//! one vote from the same judge in correction mode and is applied only for a
//! confident contradiction or refinement, protected target or not. Nothing
//! waits for the owner; every rejection stays restorable.
use super::*;
use crate::memory::candidates::{settle, AGENT_WRITE_JUDGE, AGENT_WRITE_POLICY};
use crate::memory::providers::generation;
use memory_protocol::memory::providers::generation::{Mode as GenerationMode, Request};
use registry::{Failure, Step};

/// Job source family: one relayed agent proposal at an exact revision.
pub const FAMILY: &str = "agent_writes";

#[derive(Clone)]
pub(super) struct Judge {
    pub service: Consolidation,
}
impl Judge {
    pub(super) fn register(&self, r: &mut registry::Registry) -> jobs::Result<()> {
        r.source(FAMILY, Arc::new(AgentWrites))?;
        r.register(
            registry::Descriptor {
                kind: AGENT_WRITE_JUDGE,
                capability: "remember",
                purpose: registry::PurposeClass::Learning,
            },
            Arc::new(self.clone()),
        )
    }
}

pub struct AgentWrites;
#[async_trait::async_trait]
impl Sources for AgentWrites {
    async fn validate(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        r: &Reference,
        source: &SourceRef,
    ) -> jobs::Result<()> {
        let c = load(tx, r, &source.id, source.revision).await?;
        if c.proposal.record.lineage_id != source.lineage
            || !c
                .proposal
                .sources
                .iter()
                .any(|s| s.incarnation_id == source.incarnation)
        {
            return Err(jobs::Error::Denied);
        }
        Ok(())
    }
}

async fn load(
    tx: &mut Transaction<'static, Postgres>,
    r: &Reference,
    id: &str,
    revision: i64,
) -> jobs::Result<Candidate> {
    let row=sqlx::query("SELECT c.payload,c.revision,c.status,c.owner_action_required FROM memory_write_candidates c WHERE c.binding_id=$1 AND c.tenant_id=$2 AND c.id=$3 AND c.revision=$4 AND c.payload IS NOT NULL AND c.status IN ('pending','deferred') AND c.sensitivity=ANY($5) AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=c.tenant_id AND (f.lineage_id=ANY(c.lineages) OR f.source_incarnation=ANY(c.source_incarnations))) FOR SHARE OF c")
        .bind(r.scope.binding_id).bind(r.scope.tenant_id).bind(id).bind(revision).bind(&r.scope.sensitivities).fetch_optional(&mut **tx).await?.ok_or(jobs::Error::Denied)?;
    let mut c: Candidate = serde_json::from_value(row.try_get("payload")?)?;
    c.revision = row.try_get("revision")?;
    c.status = row.try_get("status")?;
    c.owner_required |= row.try_get::<bool, _>("owner_action_required")?;
    let record = &c.proposal.record;
    // The judge only lowers authority: whatever it publishes is agent-authored
    // and judge-trusted, so it may decide owner-relayed backlog proposals too.
    if settle::unjudgeable(&c).is_some()
        || record.scope_type != r.scope.scope_type
        || record.scope_id != r.scope.upstream_project_id
    {
        return Err(jobs::Error::Denied);
    }
    formation::recheck_evidence(tx, r, &c).await?;
    Ok(c)
}

/// Queue the judge for one proposal under the Scope and Fence that admitted
/// it (or, for the backlog pass, the owner's current ones). Rows hold
/// identifiers only; one row per proposal, so queueing again is a no-op.
pub(in crate::memory) async fn queue(
    tx: &mut Transaction<'static, Postgres>,
    scope: &Scope,
    fence: &Fence,
    c: &Candidate,
    delay_seconds: i64,
) -> jobs::Result<bool> {
    let source = c.proposal.sources.first().ok_or(jobs::Error::Invalid)?;
    let reference = Reference {
        scope: scope.clone(),
        fence: fence.clone(),
        egress_revision: 0,
        workspace_id: None,
        observation_id: None,
        purpose: memory_protocol::memory::jobs::Purpose::Learning,
        sources: vec![SourceRef {
            family: FAMILY.into(),
            id: c.id.clone(),
            revision: c.revision,
            lineage: c.proposal.record.lineage_id,
            incarnation: source.incarnation_id,
        }],
    };
    // `automatic_decision` marks work whose failure is settled as a rejection.
    let n=sqlx::query("INSERT INTO memory_learning_queue(id,binding_id,kind,subject,reference,payload,available_at,expires_at) VALUES($1,$2,$3,$4,$5,'{\"automatic_decision\":true}',clock_timestamp()+make_interval(secs=>$6),clock_timestamp()+interval '7 days') ON CONFLICT DO NOTHING")
        .bind(Uuid::new_v4()).bind(scope.binding_id).bind(AGENT_WRITE_JUDGE).bind(&c.id).bind(serde_json::to_value(&reference)?).bind(delay_seconds as f64)
        .execute(&mut **tx).await?;
    Ok(n.rows_affected() == 1)
}

fn text(record: &Record) -> Value {
    json!({"title":record.title,"summary":record.summary,"content":record.content,"formation":record.metadata.get("formation")})
}

#[async_trait::async_trait]
impl registry::Handler for Judge {
    async fn execute(&self, ctx: &Context, payload: &Value) -> std::result::Result<Step, Failure> {
        let r = ctx.reference();
        let [source] = r.sources.as_slice() else {
            return Err(Failure::Permanent);
        };
        if source.family != FAMILY || ctx.checkpoint() > 1 {
            return Err(Failure::Permanent);
        }
        let mut a = self
            .service
            .store
            .access(&r.scope, &r.fence, "remember", false)
            .await
            .map_err(|e| failure(e.into()))?;
        a.learning().map_err(|e| failure(e.into()))?;
        let c = load(&mut a.tx, r, &source.id, source.revision)
            .await
            .map_err(failure)?;
        // What the proposal is compared with: the memory it names, the
        // memories a consolidated fact was marked against (EX-171), or for an
        // agent's own save its nearest neighbour and the memories whose
        // wording is close to it.
        let check = conflict::load(&mut a.tx, r, &c).await.map_err(failure)?;
        let marked = check.is_some();
        let mut related = false;
        let targets = match &c.proposal.target {
            Some(t) => match write::current_target(&mut a.tx, r, t)
                .await
                .map_err(failure)?
            {
                Some(target) => vec![target],
                // The memory changed since: decided without a model call.
                None => {
                    a.commit().await.map_err(|e| failure(e.into()))?;
                    return Ok(Step {
                        done: true,
                        result: json!({"job":ctx.job_id(),"candidate":c,"mode":"stale"}),
                    });
                }
            },
            None if ctx.checkpoint() == 1 => vec![],
            None if marked => {
                let mut current = vec![];
                for t in check.map(|check| check.targets).unwrap_or_default() {
                    current.extend(
                        write::current_target(&mut a.tx, r, &t)
                            .await
                            .map_err(failure)?,
                    );
                }
                current
            }
            None => {
                let mut found = vec![];
                if let Some(neighbour) = formation::neighbour(&mut a.tx, r, &c.proposal.record)
                    .await
                    .map_err(failure)?
                {
                    related = true;
                    found.push(neighbour);
                }
                for item in conflict::find(&mut a.tx, r, &c.proposal.record)
                    .await
                    .map_err(failure)?
                {
                    if found.len() < conflict::TARGETS && found.iter().all(|f| f.id != item.id) {
                        found.push(item);
                    }
                }
                found
            }
        };
        if marked && targets.is_empty() && ctx.checkpoint() == 0 {
            a.commit().await.map_err(|e| failure(e.into()))?;
            // Every compared memory changed since: saved as first decided.
            return Ok(Step {
                done: true,
                result: json!({"job":ctx.job_id(),"candidate":c,"mode":"cleared","votes":[]}),
            });
        }
        let record = &c.proposal.record;
        let mut candidate = json!({
            "id": "fact",
            "title": record.title,
            "summary": record.summary,
            "content": record.content,
            "kind": record.kind,
            "tags": record.tags,
            "knowledge": record.metadata.get("formation"),
        });
        let sources = c
            .proposal
            .sources
            .iter()
            .map(|source| {
                json!({
                    "source_id": source.source_id,
                    "type": source.source_type,
                    "excerpt": source.excerpt_ref,
                    "evidence_note": source.evidence_note,
                })
            })
            .collect();
        let mut evidence = json!({
            "counterexamples": crate::memory::quality::criteria::memory_audit_negative_examples(),
            "rejection_rules": crate::memory::quality::criteria::MEMORY_AUDIT_REJECTION_RULES,
        });
        if marked && !targets.is_empty() {
            // Each comparison is of the same fact. Include its full session
            // evidence once, regardless of how many targets it is judged against.
            evidence["conflict_check_sources"] = Value::Array(sources);
        } else {
            candidate["sources"] = Value::Array(sources);
        }
        let (mode, candidates) = if targets.is_empty() {
            (GenerationMode::Quality, vec![candidate])
        } else {
            let compared = targets
                .iter()
                .enumerate()
                .map(|(index, target)| {
                    let mut candidate = candidate.clone();
                    candidate["id"] = json!(wire::correction_id(index, targets.len()));
                    candidate["correction_target"] = text(target);
                    candidate
                })
                .collect();
            (GenerationMode::Correction, compared)
        };
        evidence["candidates"] = Value::Array(candidates);
        let mut request = json!(Request::new(mode, evidence));
        let offered = if targets.is_empty()
            && record.entity_id.is_none()
            && record.attribute_key.is_none()
            && record.valid_until.is_none()
            && record.expires_at.is_none()
            && matches!(record.kind.as_str(), "semantic" | "note" | "procedural")
            && !crate::memory::candidates::policy::risk(record)
        {
            copies::offer(
                &mut a.tx,
                r,
                &record.applicability,
                &record.sensitivity,
                &mut request,
            )
            .await
            .map_err(failure)?
            .pop()
            .unwrap_or_default()
        } else {
            Vec::new()
        };
        a.commit().await.map_err(|e| failure(e.into()))?;
        if payload["automatic_decision"] == true && generation::request(&request).is_err() {
            // Invalid input is deterministic. Settle under the commit fence
            // before opening a model effect; a provider failure still retries.
            return Ok(Step {
                done: true,
                result: json!({"job":ctx.job_id(),"mode":"invalid_request"}),
            });
        }
        let reply = ctx
            .model(
                self.service.quality.as_ref(),
                "memory.distill_quality_judge",
                &request,
            )
            .await?;
        let result = if targets.is_empty() {
            let mut quality = wire::quality(reply).map_err(failure)?;
            quality.same_lesson = copies::selected(&quality, &offered);
            quality.changes_lesson = copies::changed(&quality, &offered);
            json!({"job":ctx.job_id(),"candidate":c,"mode":"quality","quality":quality})
        } else {
            let votes = wire::corrections(reply, targets.len()).map_err(failure)?;
            let retired = conflict::verdict(&votes);
            if c.proposal.target.is_some()
                || (related && votes[0].relationship == "equivalent" && retired.is_none())
            {
                json!({"job":ctx.job_id(),"candidate":c,"mode":"correction","vote":votes[0],"target":targets[0]})
            } else if let Some(index) = retired {
                // EX-171: the new fact retires a memory nobody named.
                json!({"job":ctx.job_id(),"candidate":c,"mode":"contradiction","vote":votes[index],"target":targets[index]})
            } else if let Some((index, vote)) = votes
                .iter()
                .enumerate()
                .filter(|(index, vote)| {
                    vote.relationship == "equivalent"
                        && vote.score >= settle::APPROVE
                        && formation::compatible(record, &targets[*index])
                        && crate::memory::quality::criteria::memory_duplicate_identifiers_match(
                            &record.content,
                            &targets[*index].content,
                        )
                        && formation::eligible(record, &c.proposal.sources)
                })
                .max_by(|a, b| a.1.score.total_cmp(&b.1.score).then_with(|| b.0.cmp(&a.0)))
            {
                json!({"job":ctx.job_id(),"candidate":c,"mode":"correction","vote":vote,"target":targets[index]})
            } else if marked {
                json!({"job":ctx.job_id(),"candidate":c,"mode":"cleared","votes":votes})
            } else {
                // A second independent quality vote needs its own checkpoint:
                // each admitted worker step can make only one model call.
                json!({"job":ctx.job_id(),"candidate":c,"mode":"distinct","vote":votes[0],"target":targets[0]})
            }
        };
        Ok(Step {
            done: result["mode"] != "distinct",
            result,
        })
    }
    async fn commit(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        r: &Reference,
        result: &Value,
    ) -> jobs::Result<()> {
        let job = &result["job"];
        let c = if result["mode"] == "invalid_request" {
            // The refused input may exceed the checkpoint limit. Read the
            // candidate at its admitted revision instead of copying it again.
            let [source] = r.sources.as_slice() else {
                return Err(jobs::Error::Invalid);
            };
            load(tx, r, &source.id, source.revision).await?
        } else {
            let saved: Candidate = serde_json::from_value(result["candidate"].clone())?;
            let c = load(tx, r, &saved.id, saved.revision).await?;
            if json!(c) != json!(saved) {
                return Err(jobs::Error::Conflict);
            }
            c
        };
        match result["mode"].as_str() {
            Some("invalid_request") => {
                let reason = "judge_request_invalid";
                if !save_if_conflict_check(tx, r, &c, job, reason).await? {
                    write::finish(tx, r, &c, "rejected", None, settle::rejection(reason)).await?;
                }
            }
            Some("distinct") if c.proposal.target.is_none() => {},
            Some("stale") => {
                write::finish(tx, r, &c, "rejected", None, json!({"policy":settle::POLICY,"job_id":job,"reason":"target_changed","terminal":true})).await?
            }
            Some("correction") => {
                let vote: wire::Correction = serde_json::from_value(result["vote"].clone())?;
                let observed: Record = serde_json::from_value(result["target"].clone())?;
                let t = Target { id: observed.id.clone(), revision: observed.revision };
                if c.proposal.target.as_ref().is_some_and(|expected| expected.id != t.id || expected.revision != t.revision) {
                    return Err(jobs::Error::Conflict);
                }
                let decision = json!({"policy":settle::POLICY,"gate":AGENT_WRITE_POLICY,"job_id":job,"correction":vote});
                match write::current_target(tx, r, &t).await? {
                    None => {
                        write::finish(tx, r, &c, "rejected", None, json!({"policy":settle::POLICY,"job_id":job,"correction":vote,"reason":"target_changed","terminal":true})).await?
                    }
                    Some(target) if json!(target) != json!(observed) => return Err(jobs::Error::Conflict),
                    Some(target) if vote.relationship == "equivalent" && vote.score >= 0.70
                        && formation::compatible(&c.proposal.record, &target)
                        && crate::memory::quality::criteria::memory_duplicate_identifiers_match(&c.proposal.record.content, &target.content)
                        && formation::eligible(&c.proposal.record, &c.proposal.sources) => {
                        merge(tx, r, &c, &target, json!({"policy":settle::POLICY,"job_id":job,"correction":vote,"reason":"equivalent_evidence_retained","target":target.id,"terminal":true})).await?;
                    }
                    Some(target) if c.proposal.target.is_some()
                        && formation::eligible(&c.proposal.record, &c.proposal.sources)
                        && (settle::apply_correction(&vote.relationship, vote.score)
                            || (matches!(vote.relationship.as_str(), "resolves" | "supersedes") && vote.score >= 0.70)) => {
                        write::replace(tx, r, &c, &target, decision).await?;
                    }
                    // EX-228: a correction the judge does not apply is still a
                    // lesson when the quality Judge named no reason to reject
                    // it. It is saved as a new memory beside the old one,
                    // unless the judge found that it contradicts or replaces
                    // the old one.
                    Some(_) if declined_but_kept(&c, &vote.relationship) => {
                        write::publish_judged(tx, r, &c, json!({"policy":settle::POLICY,"source":POLICY,"job_id":job,"confidence":"midband","correction":vote,"reason":"correction_saved_as_new"})).await?;
                    }
                    Some(_) => {
                        write::finish(tx, r, &c, "rejected", None, json!({"policy":settle::POLICY,"job_id":job,"correction":vote,"reason":"correction_not_supported","terminal":true})).await?
                    }
                }
            }
            // EX-171: none of the compared memories is contradicted, so the
            // fact is saved exactly as consolidation first decided.
            Some("cleared") => {
                let check = conflict::load(tx, r, &c).await?.ok_or(jobs::Error::Invalid)?;
                let votes: Vec<wire::Correction> = serde_json::from_value(result["votes"].clone())?;
                save_cleared(tx, r, &c, &check, job, json!({"outcome":"cleared","votes":votes})).await?;
            }
            Some("contradiction") if c.proposal.target.is_none() => {
                let vote: wire::Correction = serde_json::from_value(result["vote"].clone())?;
                let observed: Record = serde_json::from_value(result["target"].clone())?;
                if !conflict::replaces(&vote) {
                    return Err(jobs::Error::Invalid);
                }
                let t = Target { id: observed.id.clone(), revision: observed.revision };
                // A compared memory that changed since is compared again.
                let target = write::current_target(tx, r, &t).await?.filter(|target| json!(target) == json!(observed)).ok_or(jobs::Error::Conflict)?;
                let check = json!({"policy":conflict::POLICY,"outcome":"replaced","target":t});
                // EX-290: a successor that cannot carry every source would fail
                // the same way after each new vote.
                let fits = write::successor_fits(tx, r, &c, &target).await?;
                if fits && conflict::replaceable(&c.proposal.record, &target)
                    && formation::eligible(&c.proposal.record, &c.proposal.sources) {
                    write::replace(tx, r, &c, &target, json!({"policy":settle::POLICY,"gate":AGENT_WRITE_POLICY,"job_id":job,"correction":vote,"conflict_check":check})).await?;
                } else if let Some(check) = conflict::load(tx, r, &c).await? {
                    save_cleared(tx, r, &c, &check, job, json!({"outcome":if fits {"not_replaceable"} else {"source_limit"},"votes":[vote]})).await?;
                } else {
                    write::finish(tx, r, &c, "rejected", None, json!({"policy":settle::POLICY,"job_id":job,"correction":vote,"reason":if fits {"judge_rejected"} else {"correction_source_limit"},"target":target.id,"terminal":true})).await?
                }
            }
            Some("quality") => {
                let quality: wire::Quality = serde_json::from_value(result["quality"].clone())?;
                let outcome = if crate::memory::candidates::policy::narration(&c.proposal.record)
                    || !formation::eligible(&c.proposal.record, &c.proposal.sources) {
                    settle::Outcome::Reject
                } else {
                    settle::one_vote(quality.score, settle::strict(&c))
                };
                let confidence = match outcome {
                    settle::Outcome::Live => "trusted",
                    settle::Outcome::Midband => "midband",
                    settle::Outcome::Reject => {
                        write::finish(tx, r, &c, "rejected", None, json!({"policy":settle::POLICY,"gate":AGENT_WRITE_POLICY,"job_id":job,"quality":quality,"reason":"judge_rejected","terminal":true})).await?;
                        ""
                    }
                };
                if !confidence.is_empty() {
                    // Recheck duplicates under the binding lock: a near-identical
                    // live memory already says this, so the proposal merges into
                    // it as retained evidence.
                    let confirmed = match &quality.same_lesson {
                        Some(t) => copies::confirmed(tx, r, &c.proposal.record, t, None).await?,
                        None => None,
                    };
                    let duplicate = match confirmed {
                        Some(item) => Some(item),
                        None => formation::neighbour(tx, r, &c.proposal.record).await?
                            .filter(|item| formation::exact(&c.proposal.record, item)),
                    };
                    if let Some(target) = duplicate {
                        merge(tx, r, &c, &target, json!({"policy":settle::POLICY,"job_id":job,"quality":quality,"reason":"duplicate_of_live_memory","target":target.id,"terminal":true})).await?;
                    } else {
                        // The vote travels with the published memory as its evidence.
                        let mut judged = c.clone();
                        judged.proposal.record.metadata["independent_quality"] = json!(quality);
                        write::publish_judged(tx, r, &judged, json!({"policy":settle::POLICY,"gate":AGENT_WRITE_POLICY,"job_id":job,"confidence":confidence,"score":quality.score})).await?;
                    }
                }
            }
            _ => return Err(jobs::Error::Invalid),
        }
        sqlx::query("UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1 WHERE binding_id=$1").bind(r.scope.binding_id).execute(&mut **tx).await?;
        Ok(())
    }
}

/// EX-171: the judge never ran for a consolidated fact that only waited for
/// its conflict check (no judge for seven days, or a refused admission). The
/// check must never cost a fact, so it is saved as first decided. False for
/// any other proposal, and for one whose evidence no longer holds.
pub(in crate::memory) async fn save_unchecked(
    tx: &mut Transaction<'static, Postgres>,
    r: &Reference,
    id: &str,
    reason: &str,
) -> jobs::Result<bool> {
    let revision: Option<i64> = sqlx::query_scalar("SELECT revision FROM memory_write_candidates WHERE binding_id=$1 AND id=$2 AND payload IS NOT NULL AND status IN ('pending','deferred')")
        .bind(r.scope.binding_id).bind(id).fetch_optional(&mut **tx).await?;
    let Some(revision) = revision else {
        return Ok(false);
    };
    let c = match load(tx, r, id, revision).await {
        Ok(c) => c,
        Err(jobs::Error::Denied | jobs::Error::Conflict) => return Ok(false),
        Err(e) => return Err(e),
    };
    save_if_conflict_check(tx, r, &c, &Value::Null, reason).await
}

/// A live memory already says this: keep the proposal's sources on it, or, when
/// it has no room for them, settle the proposal without claiming they were
/// attached (EX-290). That rejection keeps the whole proposal.
async fn merge(
    tx: &mut Transaction<'static, Postgres>,
    r: &Reference,
    c: &Candidate,
    target: &Record,
    mut evidence: Value,
) -> jobs::Result<()> {
    let parents = [
        c.proposal.record.lineage_parents.clone(),
        vec![c.proposal.record.lineage_id],
    ]
    .concat();
    match formation::reinforce(tx, r, target, &c.proposal.sources, &parents).await? {
        formation::Reinforced::Attached => {
            write::finish(tx, r, c, "merged", Some(&target.id), evidence).await
        }
        formation::Reinforced::SourceLimit => {
            evidence["reason"] = json!(formation::SOURCE_LIMIT);
            evidence["source_attached"] = json!(false);
            write::finish(tx, r, c, "rejected", None, evidence).await
        }
    }
}

fn declined_but_kept(c: &Candidate, relationship: &str) -> bool {
    let quality: Option<wire::Quality> =
        serde_json::from_value(c.proposal.record.metadata["independent_quality"].clone())
            .ok()
            .flatten();
    // The same midband floor as a new fact (reconcile): below it, not kept.
    quality.is_some_and(|q| {
        q.reasons()
            && q.rejection.is_none()
            && settle::one_vote(q.score, false) != settle::Outcome::Reject
    }) && !matches!(relationship, "contradicts" | "resolves" | "supersedes")
        && formation::eligible(&c.proposal.record, &c.proposal.sources)
}
async fn save_if_conflict_check(
    tx: &mut Transaction<'static, Postgres>,
    r: &Reference,
    c: &Candidate,
    job: &Value,
    reason: &str,
) -> jobs::Result<bool> {
    let Some(check) = conflict::load(tx, r, c).await? else {
        return Ok(false);
    };
    save_cleared(
        tx,
        r,
        c,
        &check,
        job,
        json!({"outcome":"not_checked","reason":reason}),
    )
    .await?;
    Ok(true)
}

/// Save a consolidated fact the conflict check cleared, as first decided.
async fn save_cleared(
    tx: &mut Transaction<'static, Postgres>,
    r: &Reference,
    c: &Candidate,
    decided: &conflict::Check,
    job: &Value,
    check: Value,
) -> jobs::Result<()> {
    let score = c.proposal.record.metadata["independent_quality"]["score"].clone();
    match decided.otherwise.as_str() {
        "safe" if !c.owner_required => write::publish(tx, r, c, None).await,
        decided @ ("promoted" | "midband") => {
            let confidence = if decided == "midband" {
                "midband"
            } else {
                "trusted"
            };
            write::publish_judged(tx, r, c, json!({"policy":settle::POLICY,"source":POLICY,"job_id":job,"confidence":confidence,"score":score,"conflict_check":check})).await?;
            Ok(())
        }
        _ => Err(jobs::Error::Invalid),
    }
}
