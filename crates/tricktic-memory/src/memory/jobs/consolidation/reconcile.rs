use super::*;
use crate::memory::candidates::settle;
#[derive(Clone, Serialize)]
struct Considered {
    id: String,
    revision: i64,
    similarity: f64,
}

/// Where a word of a text counts in `similarity`, and how much.
pub(in crate::memory) fn place(token: &str) -> (usize, f32) {
    fn hash(t: &[u8], seed: u64) -> u64 {
        t.iter().fold(seed, |h, b| {
            (h ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3)
        })
    }
    let t = token.to_lowercase();
    let index = (hash(t.as_bytes(), 0xcbf2_9ce4_8422_2325) as usize) % 256;
    let sign = if hash(t.as_bytes(), 0x9e37_79b9_7f4a_7c15) & 1 == 0 {
        1.0
    } else {
        -1.0
    };
    (index, sign * (1.0 + t.len().min(32) as f32 / 32.0))
}

// Metrix's explicit local hashing space: 256 dimensions, FNV-1a and signed
// token-length weights. These vectors never share a cloud vector space.
pub(in crate::memory) fn similarity(a: &str, b: &str) -> f64 {
    fn vector(s: &str) -> Vec<f32> {
        let mut v = vec![0.0f32; 256];
        for token in s
            .split(|c: char| !c.is_alphanumeric())
            .filter(|s| !s.is_empty())
        {
            let (index, weight) = place(token);
            v[index] += weight;
        }
        let norm = v.iter().map(|n| n * n).sum::<f32>().sqrt();
        if norm > 0.0 {
            for n in &mut v {
                *n /= norm;
            }
        }
        v
    }
    let a = vector(a);
    let b = vector(b);
    f64::from(
        a.iter()
            .zip(b)
            .map(|(a, b)| a * b)
            .sum::<f32>()
            .clamp(0.0, 1.0),
    )
}
#[allow(clippy::too_many_arguments)]
pub(super) async fn apply(
    tx: &mut Transaction<'static, Postgres>,
    r: &Reference,
    job: Uuid,
    ordinal: i32,
    s: &source::Snapshot,
    o: &Options,
    f: &wire::Fact,
    q: Option<&wire::Quality>,
    reflection: bool,
    embedding: Option<&embedding::Vector>,
) -> jobs::Result<()> {
    let sources = write::sources(s, job);
    let draft = write::draft(r, job, s, f, q, None, reflection);
    if let Some(t) = q.and_then(|q| q.same_lesson.as_ref()) {
        if o.supersedes.is_none()
            && !s.document()
            && !o.direct_handoff
            && !wire::narration(f)
            && !crate::memory::candidates::policy::risk(&draft)
            && policy::rejected(&f.content).is_none()
            && formation::eligible(&draft, &sources)
        {
            if let Some(target) = copies::confirmed(tx, r, &draft, t, Some((job, ordinal))).await? {
                let reason =
                    match formation::reinforce(tx, r, &target, &sources, &draft.lineage_parents)
                        .await?
                    {
                        formation::Reinforced::Attached => "equivalent_lesson",
                        formation::Reinforced::SourceLimit => formation::SOURCE_LIMIT,
                    };
                return decision(
                    tx,
                    r,
                    job,
                    ordinal,
                    "noop",
                    reason,
                    None,
                    Some(&target.id),
                    &json!({"fact":f,"quality":q,"sources":sources,"terminal":true}),
                    &[target.lineage_id],
                )
                .await;
            }
        }
    }
    // Reinforce only the same applicability, sensitivity and ordinary pending
    // candidate. Never mutate an immutable proposal or reset its review/TTL.
    if !s.document()
        && !wire::narration(f)
        && !o.direct_handoff
        && o.supersedes.is_none()
        && !crate::memory::candidates::policy::risk(&write::draft(
            r, job, s, f, q, None, reflection,
        ))
        && policy::rejected(&f.content).is_none()
        && q.is_some_and(|q| q.verdict != wire::Verdict::Reject && q.score >= 0.30)
    {
        let values:Vec<Value>=sqlx::query_scalar("SELECT payload FROM memory_write_candidates c WHERE binding_id=$1 AND sensitivity=$2 AND status IN ('pending','deferred') AND payload IS NOT NULL AND payload->>'owner_required'='false' AND payload#>'{proposal,record,applicability}'=$3 AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences e WHERE e.tenant_id=c.tenant_id AND (e.lineage_id=ANY(c.lineages) OR e.source_incarnation=ANY(c.source_incarnations))) AND (c.admission_id IS NULL OR EXISTS(SELECT 1 FROM memory_write_admissions a WHERE a.id=c.admission_id AND a.revoked_at IS NULL AND NOT a.excluded AND a.expires_at>clock_timestamp() AND a.fence=$4)) ORDER BY created_at DESC,id LIMIT 100")
            .bind(r.scope.binding_id).bind(&s.sensitivity).bind(serde_json::to_value(&s.applicability)?).bind(serde_json::to_value(&r.fence)?).fetch_all(&mut **tx).await?;
        let best = values
            .into_iter()
            .map(serde_json::from_value::<Candidate>)
            .collect::<std::result::Result<Vec<_>, _>>()?
            .into_iter()
            .filter(|c| !crate::memory::candidates::policy::narration(&c.proposal.record))
            .map(|c| {
                let score = similarity(&f.content, &c.proposal.record.content);
                (c, score)
            })
            .filter(|(c, score)| {
                *score >= 0.95
                    && exact_fact(f, &c.proposal.record)
                    && crate::memory::quality::criteria::memory_duplicate_identifiers_match(
                        &f.content,
                        &c.proposal.record.content,
                    )
            })
            .max_by(|a, b| a.1.total_cmp(&b.1));
        if let Some((c, score)) = best {
            let parents = s.sources().iter().map(|s| s.lineage).collect::<Vec<_>>();
            let incarnations = s
                .sources()
                .iter()
                .map(|s| s.incarnation)
                .collect::<Vec<_>>();
            sqlx::query("UPDATE memory_write_candidates SET lineages=ARRAY(SELECT DISTINCT unnest(lineages||$2::uuid[])),source_incarnations=ARRAY(SELECT DISTINCT unnest(source_incarnations||$3::uuid[])) WHERE id=$1 AND status IN ('pending','deferred')")
                .bind(&c.id).bind(&parents).bind(incarnations).execute(&mut **tx).await?;
            write::derive(
                tx,
                r.scope.tenant_id,
                c.proposal.record.lineage_id,
                &parents,
            )
            .await?;
            return decision(
                tx,
                r,
                job,
                ordinal,
                "noop",
                "pending_candidate_reinforced",
                Some(&c.id),
                None,
                &json!({"fact":f,"quality":q,"similarity":score,"sources":sources}),
                &[c.proposal.record.lineage_id],
            )
            .await;
        }
    }
    let mut cursor: Option<String> = None;
    let mut items = vec![];
    // EX-171: current memories whose wording is close to the fact.
    let mut close = vec![];
    loop {
        let values=sqlx::query("SELECT v.id,v.payload,x.embedding FROM memory_item_versions v LEFT JOIN memory_retrieval_vectors x ON x.tenant_id=v.tenant_id AND x.item_id=v.id AND x.item_revision=v.revision AND x.model_space=$6 WHERE v.binding_id=$1 AND v.tenant_id=$2 AND v.is_latest AND v.status='active' AND v.payload IS NOT NULL AND v.sensitivity=$3 AND v.payload->'applicability'=$4 AND v.payload->>'kind' IN ('semantic','note') AND NOT v.id=ANY($5) AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences e WHERE e.tenant_id=v.tenant_id AND e.lineage_id=v.lineage_id) AND NOT EXISTS(SELECT 1 FROM memory_item_sources src WHERE src.tenant_id=v.tenant_id AND src.item_id=v.id AND (src.payload IS NULL OR coalesce(src.payload->>'revoked','false')='true' OR coalesce(src.payload#>>'{metadata,revoked}','false')='true' OR EXISTS(SELECT 1 FROM memory_item_erasure_fences e WHERE e.tenant_id=src.tenant_id AND e.source_incarnation=src.incarnation_id))) AND ($7::text IS NULL OR v.id>$7) ORDER BY v.id LIMIT 200 FOR SHARE OF v")
        .bind(r.scope.binding_id).bind(r.scope.tenant_id).bind(&s.sensitivity).bind(serde_json::to_value(&s.applicability)?).bind(r.sources.iter().map(|s|s.id.clone()).collect::<Vec<_>>()).bind(embedding.map(|e|json!(e.space.encoding))).bind(&cursor).fetch_all(&mut **tx).await?;
        if values.is_empty() {
            break;
        }
        cursor = Some(values.last().expect("nonempty page").try_get("id")?);
        for row in values {
            let item: Record = serde_json::from_value(row.try_get("payload")?)?;
            if item.metadata["source"] == "owner_correction"
                || item.deleted_at.is_some()
                || !domain::policy::recallable(
                    &item,
                    &domain::policy::Selection {
                        business_context_id: crate::memory::domain::policy::business_context(
                            &r.scope,
                        ),
                        workspace_id: r.workspace_id,
                        observation_id: r.observation_id,
                        include_historical_workspaces: false,
                    },
                    OffsetDateTime::now_utc(),
                )
            {
                continue;
            }
            // Another fact of this same run is its sibling, never its
            // stale predecessor. EX-214: a memory keyed to an entity and
            // attribute is compared too; its next version keeps the key.
            if conflict::replaceable(&draft, &item)
                && !exact_fact(f, &item)
                && item.created_by_actor_id.as_deref() != Some(job.to_string().as_str())
            {
                conflict::keep(&mut close, &item, similarity(&f.content, &item.content));
            }
            if !formation::compatible(&draft, &item)
                || item.entity_id.is_some()
                || item.attribute_key.is_some()
            {
                continue;
            }
            let score = if let Some(e) = embedding {
                let indexed: Option<Vec<f64>> = row.try_get("embedding")?;
                let vector = if let Some(vector) = indexed {
                    vector
                } else {
                    // A newly materialized ADD has the exact encoded fact body.
                    // Merged successors require the explicit reindex workflow.
                    let value:Option<Value>=sqlx::query_scalar("SELECT d.payload->'embedding' FROM memory_consolidation_decisions d JOIN memory_write_candidates c ON c.id=d.candidate_id WHERE d.binding_id=$1 AND c.result_id=$2 AND d.payload#>>'{fact,content}'=$3 AND d.payload->'embedding'->'space'=$4 ORDER BY d.id LIMIT 1")
                    .bind(r.scope.binding_id).bind(&item.id).bind(&item.content).bind(json!(e.space)).fetch_optional(&mut **tx).await?.flatten();
                    let cached: embedding::Vector =
                        serde_json::from_value(value.ok_or(jobs::Error::Unavailable)?)?;
                    cached.values()?
                };
                e.similarity(&vector)?
            } else {
                similarity(&f.content, &item.content)
            };
            if crate::memory::quality::criteria::memory_duplicate_identifiers_match(
                &f.content,
                &item.content,
            ) || (f.knowledge.is_some() && formation::related(&draft, &item))
            {
                let score = if formation::related(&draft, &item) && f.knowledge.is_some() {
                    score.max(0.96)
                } else {
                    score
                };
                items.push((item, score));
            }
        }
        items.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.id.cmp(&b.0.id)));
        items.truncate(5);
    }
    let considered = items
        .iter()
        .map(|(i, similarity)| Considered {
            id: i.id.clone(),
            revision: i.revision,
            similarity: *similarity,
        })
        .collect::<Vec<_>>();
    let top = items.first();
    let (mut op, mut reason, mut target) =
        if o.supersedes.is_none() && top.is_some_and(|(item, _)| exact_fact(f, item)) {
            ("noop", "duplicate_content", top.map(|(i, _)| i.clone()))
        } else if o.supersedes.is_none() && top.is_some_and(|(_, v)| *v >= 0.95) {
            ("update", "near_duplicate", top.map(|(i, _)| i.clone()))
        } else {
            ("add", "new_fact", None)
        };
    // EXUSE-44: semantic duplicates become correction proposals and require a
    // fresh target judgment. Reconciliation must never replace the target here.
    if top.is_some_and(|(_, score)| {
        *score >= crate::memory::quality::criteria::MEMORY_DUPLICATE_SIMILARITY_THRESHOLD
    }) && o.supersedes.is_none()
        && op != "noop"
    {
        op = "supersede";
        reason = "duplicate_correction_requires_review";
        target = top.map(|(item, _)| item.clone());
    }
    let mut stale = false;
    if op == "add" {
        if let Some(t) = &o.supersedes {
            let (value,current):(Value,bool)=sqlx::query_as("SELECT payload,is_latest FROM memory_item_versions v WHERE tenant_id=$1 AND binding_id=$2 AND id=$3 AND sensitivity=ANY($4) AND payload IS NOT NULL AND status<>'deleted' AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences e WHERE e.tenant_id=v.tenant_id AND e.lineage_id=v.lineage_id) FOR SHARE OF v")
                .bind(r.scope.tenant_id).bind(r.scope.binding_id).bind(&t.id).bind(&r.scope.sensitivities).fetch_optional(&mut **tx).await?.ok_or(jobs::Error::Denied)?;
            let item: Record = serde_json::from_value(value)?;
            if item.applicability != s.applicability || item.sensitivity != s.sensitivity {
                return Err(jobs::Error::Denied);
            }
            stale = !current || item.revision != t.revision;
            op = "supersede";
            reason = if stale {
                "target_revision_changed"
            } else {
                "explicit_conflict"
            };
            target = Some(item);
        }
    }
    let owner_required = s.document()
        || s.sensitivity == "sensitive"
        || target.as_ref().is_some_and(Record::requires_owner)
        || op == "supersede"
        || crate::memory::candidates::policy::risk(&write::draft(
            r,
            job,
            s,
            f,
            q,
            target.as_ref(),
            reflection,
        ));
    if s.document() && op == "update" {
        op = "supersede";
        reason = "document_owner_review";
    }
    if op == "update" && owner_required {
        op = "supersede";
        reason = "authority_ceiling_requires_review";
    }
    let narration = !s.document() && (o.direct_handoff || wire::narration(f));
    let redundant = reflection
        && s.evidence
            .iter()
            .any(|e| normalize(&e.content) == normalize(&f.content));
    let parents = target
        .as_ref()
        .map(|t| vec![t.lineage_id])
        .unwrap_or_default();
    let content_rejected = policy::rejected(&f.content);
    // EX-14: rejected content and narration are terminal even when they would
    // have needed the owner; nothing is kept waiting for a review.
    if content_rejected.is_some()
        || op == "noop"
        || (op == "update" && ordinal > 0)
        || redundant
        || narration
    {
        let mut why = if let Some(reason) = content_rejected {
            reason
        } else if redundant {
            "reflection_duplicates_source_memory"
        } else if narration && op != "noop" {
            "episodic_narration_only"
        } else if op == "update" {
            "extra_fact_provenance_only"
        } else {
            reason
        };
        if why == "duplicate_content"
            && q.is_some_and(|q| q.score >= 0.70)
            && formation::eligible(&draft, &sources)
        {
            if let Some(target) = &target {
                if formation::reinforce(tx, r, target, &sources, &draft.lineage_parents).await?
                    == formation::Reinforced::SourceLimit
                {
                    why = formation::SOURCE_LIMIT;
                }
            }
        }
        return decision(tx,r,job,ordinal,"noop",why,None,target.as_ref().map(|t|t.id.as_str()),&json!({"fact":f,"quality":q,"considered":considered,"sources":sources,"terminal":true}),&parents).await;
    }
    let c = write::candidate(
        tx,
        r,
        job,
        s,
        f,
        q,
        target.as_ref(),
        o.supersedes.as_ref().filter(|_| stale),
        owner_required,
        reflection,
        &sources,
    )
    .await?;
    let owner_required = c.owner_required;
    let eligible = formation::eligible(&c.proposal.record, &sources)
        && matches!(r.scope.scope_type.as_str(), "project" | "global_user")
        && (!reflection || s.evidence.len() >= 2)
        && f.kind.as_deref().unwrap_or("semantic") == "semantic";
    // EX-228: a reason the Judge names rejects the fact at any score.
    let safe = q.is_some_and(|q| {
        q.verdict == wire::Verdict::Approve && q.score >= 0.70 && q.rejection.is_none()
    }) && !owner_required
        && eligible;
    // EX-228: Cognee's acceptance rule. With a reasons vote, a fact is
    // rejected only for a named reason (already known, not lasting, not
    // supported); prose procedures may go live too. The midband floor stays:
    // the store publishes an automatic decision only at 0.50 or more, and a
    // fact that needs the owner still needs a confident score.
    let reasons = q.filter(|q| q.reasons());
    let kept = reasons.is_some_and(|q| {
        q.rejection.is_none()
            && formation::eligible(&c.proposal.record, &sources)
            && matches!(r.scope.scope_type.as_str(), "project" | "global_user")
            && (!reflection || s.evidence.len() >= 2)
            && matches!(
                f.kind.as_deref().unwrap_or("semantic"),
                "semantic" | "procedural"
            )
            && (!owner_required || settle::one_vote(q.score, true) == settle::Outcome::Live)
    });
    // EX-14: every other fact gets its final decision here. A correction of
    // a live memory goes to the correction judge; otherwise the extraction's
    // quality vote decides with the shared one-vote rule, and a fact that
    // cannot go live automatically is rejected with its reason.
    let correction = op == "supersede" && target.is_some();
    let outcome = q.map(|q| settle::one_vote(q.score, owner_required));
    let disposition = if safe {
        "promoted"
    } else if correction {
        "judge"
    } else if op == "update" {
        "rejected"
    } else if let Some(q) = reasons {
        match (kept, settle::one_vote(q.score, false)) {
            (true, settle::Outcome::Live) => "promoted",
            (true, settle::Outcome::Midband) => "midband",
            _ => "rejected",
        }
    } else {
        match outcome {
            Some(settle::Outcome::Live) if eligible => "promoted",
            Some(settle::Outcome::Midband) if eligible => "midband",
            _ => "rejected",
        }
    };
    // EX-171: a fact about to be saved beside a current memory it closely
    // resembles is first compared with it. The judge retires that memory only
    // for a confirmed contradiction; otherwise the fact is saved as decided
    // here, so the check never costs a fact.
    // EX-214: the quality Judge, shown this memory among the possible copies,
    // said the fact changes a value it states. It is compared first, however
    // different the wording; the correction judge still decides.
    if let Some(t) = q.and_then(|q| q.changes_lesson.as_ref()) {
        if let Some(item) = write::current_target(tx, r, t).await? {
            if conflict::replaceable(&c.proposal.record, &item)
                && !exact_fact(f, &item)
                && item.created_by_actor_id.as_deref() != Some(job.to_string().as_str())
            {
                let near = similarity(&f.content, &item.content);
                close.retain(|(kept, _)| kept.id != item.id);
                close.insert(0, (item, near));
                close.truncate(conflict::TARGETS);
            }
        }
    }
    let checked = op == "add"
        && target.is_none()
        && !close.is_empty()
        && matches!(disposition, "promoted" | "midband")
        && settle::unjudgeable(&c).is_none();
    let check = checked.then(|| conflict::marker(&close, if safe { "safe" } else { disposition }));
    let disposition = if checked {
        reason = "possible_contradiction";
        "judge"
    } else {
        disposition
    };
    let compared = checked.then(|| close[0].0.id.clone());
    let why = if let Some(rejection) = reasons.and_then(|q| q.rejection) {
        rejection.reason()
    } else if reasons.is_some() && op != "update" {
        if kept {
            "distill_quality_score_below_automatic_floor"
        } else {
            "fact_not_automatically_promoted"
        }
    } else if q.is_some_and(|q| q.verdict == wire::Verdict::Reject || q.score < 0.30) {
        "distill_quality_score_below_noise_floor"
    } else if op == "update" {
        "near_duplicate_needs_confident_vote"
    } else if outcome == Some(settle::Outcome::Reject) {
        "distill_quality_score_below_automatic_floor"
    } else if !eligible {
        "fact_not_automatically_promoted"
    } else {
        "unscored"
    };
    decision(tx,r,job,ordinal,op,reason,Some(&c.id),target.as_ref().map(|t|t.id.as_str()).or(compared.as_deref()),&json!({"fact":f,"quality":q,"considered":considered,"sources":sources,"disposition":disposition,"policy":POLICY,"embedding":embedding,"conflict_check":check}),&[parents,vec![c.proposal.record.lineage_id]].concat()).await?;
    match disposition {
        "promoted" if safe => write::publish(tx, r, &c, target.as_ref()).await?,
        "promoted" | "midband" => {
            write::publish_judged(tx, r, &c, json!({"policy":settle::POLICY,"source":POLICY,"job_id":job,"confidence":if disposition=="midband"{"midband"}else{"trusted"},"score":q.map(|q|q.score)})).await?;
        }
        "judge" => {
            judge::queue(tx, &r.scope, &r.fence, &c, 0).await?;
        }
        _ => {
            write::finish(tx,r,&c,"rejected",None,json!({"policy":POLICY,"automatic_decision":settle::POLICY,"reason":why,"terminal":true})).await?;
        }
    }
    Ok(())
}
fn exact_fact(f: &wire::Fact, item: &Record) -> bool {
    f.knowledge.as_ref().map(|k| json!(k)) == item.metadata.get("formation").cloned()
        && item.entity_id.is_none()
        && item.attribute_key.is_none()
        && item.valid_until.is_none()
        && item.expires_at.is_none()
        && json!(f.tags) == item.tags
        && f.content == item.content
        && f.title == item.title
        && f.summary.as_deref().unwrap_or("") == item.summary
        && f.kind.as_deref().unwrap_or("semantic") == item.kind
}

fn normalize(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}
#[allow(clippy::too_many_arguments)]
pub(super) async fn decision(
    tx: &mut Transaction<'static, Postgres>,
    r: &Reference,
    job: Uuid,
    ordinal: i32,
    op: &str,
    reason: &str,
    candidate: Option<&str>,
    target: Option<&str>,
    payload: &Value,
    extra: &[Uuid],
) -> jobs::Result<()> {
    let mut lineages = r
        .sources
        .iter()
        .map(|s| s.lineage)
        .chain(extra.iter().copied())
        .collect::<Vec<_>>();
    lineages.sort();
    lineages.dedup();
    sqlx::query("INSERT INTO memory_consolidation_decisions(id,job_id,tenant_id,binding_id,actor_id,ordinal,operation,reason,candidate_id,target_id,lineages,incarnations,payload) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)")
        .bind(Uuid::new_v4()).bind(job).bind(r.scope.tenant_id).bind(r.scope.binding_id).bind(r.scope.actor_id).bind(ordinal).bind(op).bind(reason).bind(candidate).bind(target).bind(lineages).bind(r.sources.iter().map(|s|s.incarnation).collect::<Vec<_>>()).bind(payload).execute(&mut **tx).await?;
    Ok(())
}
