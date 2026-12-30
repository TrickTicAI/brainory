//! Shortlist complete lessons for the existing session Judge. A word match
//! only selects a comparison. The Judge must confirm equivalence in meaning.
use super::*;
use std::collections::BTreeSet;

const NEIGHBOURS: usize = 3;

fn words(title: &str, summary: &str, body: &str) -> BTreeSet<String> {
    [title, summary, body]
        .into_iter()
        .flat_map(|text| text.split(|c: char| !c.is_alphanumeric()))
        .filter(|word| word.chars().count() >= 4)
        .map(str::to_lowercase)
        .collect()
}

fn overlap(a: &BTreeSet<String>, b: &BTreeSet<String>) -> f64 {
    let common = a.intersection(b).count();
    common as f64 / (a.len() + b.len() - common).max(1) as f64
}

// Notes and semantic memories both store ordinary lessons. A procedure keeps its kind.
fn lesson_kind(kind: &str) -> &str {
    if kind == "note" {
        "semantic"
    } else {
        kind
    }
}

fn applicable(
    item: &Record,
    r: &Reference,
    applicability: &Applicability,
    sensitivity: &str,
) -> bool {
    item.entity_id.is_none()
        && item.attribute_key.is_none()
        && offerable(item, r, applicability, sensitivity)
}

/// What the Judge may be shown. A memory keyed to an entity and attribute is
/// shown too (EX-214): a new fact can change its value. It can never be
/// confirmed as the same lesson (`applicable`), only replaced through the
/// correction judge.
fn offerable(
    item: &Record,
    r: &Reference,
    applicability: &Applicability,
    sensitivity: &str,
) -> bool {
    item.metadata["source"] != "owner_correction"
        && item.scope_id == r.scope.upstream_project_id
        && item.scope_type == r.scope.scope_type
        && &item.applicability == applicability
        && item.sensitivity == sensitivity
        && item.valid_until.is_none()
        && item.expires_at.is_none()
        && domain::policy::recallable(
            item,
            &domain::policy::Selection {
                business_context_id: domain::policy::business_context(&r.scope),
                workspace_id: r.workspace_id,
                observation_id: r.observation_id,
                include_historical_workspaces: false,
            },
            OffsetDateTime::now_utc(),
        )
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum Compared {
    Memory(Target),
    EarlierFact { earlier_fact: i32 },
}

struct Neighbour {
    score: f64,
    target: Compared,
    lesson: Value,
}

/// Add only whole records that fit. Omitting a comparison leaves the
/// ordinary quality and correction paths intact.
pub(super) async fn offer(
    tx: &mut Transaction<'static, Postgres>,
    r: &Reference,
    applicability: &Applicability,
    sensitivity: &str,
    request: &mut Value,
) -> jobs::Result<Vec<Vec<Compared>>> {
    let facts = request["evidence"]["candidates"]
        .as_array()
        .ok_or(jobs::Error::Invalid)?;
    let tokens: Vec<_> = facts
        .iter()
        .map(|f| {
            words(
                f["title"].as_str().unwrap_or_default(),
                f["summary"].as_str().unwrap_or_default(),
                f["content"].as_str().unwrap_or_default(),
            )
        })
        .collect();
    let mut near: Vec<Vec<Neighbour>> = facts.iter().map(|_| Vec::new()).collect();
    let mut cursor: Option<String> = None;
    loop {
        let page: Vec<Value> = sqlx::query_scalar(
            "SELECT v.payload FROM memory_item_versions v
             WHERE v.binding_id=$1 AND v.tenant_id=$2 AND v.is_latest AND v.status='active'
               AND v.payload IS NOT NULL AND v.sensitivity=$3 AND v.payload->'applicability'=$4
               AND v.payload->>'kind' IN ('semantic','note','procedural') AND NOT v.id=ANY($5)
               AND ($6::text IS NULL OR v.id>$6)
               AND NOT EXISTS (SELECT 1 FROM memory_item_erasure_fences e WHERE e.tenant_id=v.tenant_id AND e.lineage_id=v.lineage_id)
               AND NOT EXISTS (SELECT 1 FROM memory_item_sources src WHERE src.tenant_id=v.tenant_id AND src.item_id=v.id
                   AND (src.payload IS NULL OR src.payload->>'revoked'='true' OR src.payload#>>'{metadata,revoked}'='true'
                   OR src.payload->>'deleted_at' IS NOT NULL OR EXISTS (SELECT 1 FROM memory_item_erasure_fences e
                       WHERE e.tenant_id=v.tenant_id AND e.source_incarnation=src.incarnation_id)))
             ORDER BY v.id LIMIT 200")
            .bind(r.scope.binding_id).bind(r.scope.tenant_id).bind(sensitivity)
            .bind(json!(applicability)).bind(r.sources.iter().map(|src| &src.id).collect::<Vec<_>>())
            .bind(&cursor).fetch_all(&mut **tx).await?;
        if page.is_empty() {
            break;
        }
        for payload in page {
            let item: Record = serde_json::from_value(payload)?;
            cursor = Some(item.id.clone());
            if !offerable(&item, r, applicability, sensitivity) {
                continue;
            }
            let tokens_of_item = words(&item.title, &item.summary, &item.content);
            for (index, fact) in facts.iter().enumerate() {
                if lesson_kind(fact["kind"].as_str().unwrap_or("semantic"))
                    != lesson_kind(&item.kind)
                {
                    continue;
                }
                let score = overlap(&tokens[index], &tokens_of_item);
                let candidates = &mut near[index];
                if score == 0.0
                    || (candidates.len() == NEIGHBOURS
                        && candidates.last().is_some_and(|n| n.score >= score))
                {
                    continue;
                }
                // Compare the stored claim and its qualifications. Source quotes
                // and IDs support that claim and can differ on corroboration.
                let mut knowledge = item.metadata.get("formation").cloned();
                if let Some(fields) = knowledge.as_mut().and_then(Value::as_object_mut) {
                    fields.remove("evidence");
                }
                let lesson = json!({"title":item.title,"content":item.content,"summary":item.summary,"knowledge":knowledge});
                if domain::raw_secret_signal(&lesson.to_string()).is_some() {
                    continue;
                }
                candidates.push(Neighbour {
                    score,
                    target: Compared::Memory(Target {
                        id: item.id.clone(),
                        revision: item.revision,
                    }),
                    lesson,
                });
                candidates.sort_by(|a, b| b.score.total_cmp(&a.score));
                candidates.truncate(NEIGHBOURS);
            }
        }
    }
    // Facts in this same vote are written in ordinal order. Compare the
    // closest earlier one too, then require its actual promotion at write time.
    for (index, fact) in facts.iter().enumerate() {
        let previous = facts[..index]
            .iter()
            .enumerate()
            .filter(|(_, other)| other["kind"] == fact["kind"])
            .filter_map(|(i, other)| {
                let score = overlap(&tokens[index], &tokens[i]);
                let ordinal = other["id"]
                    .as_str()?
                    .strip_prefix("fact-")?
                    .parse::<i32>()
                    .ok()?;
                (score > 0.0).then_some((score, ordinal, other))
            })
            .max_by(|a, b| a.0.total_cmp(&b.0));
        if let Some((score, earlier_fact, other)) = previous {
            let lesson = json!({"title":other["title"],"content":other["content"],"summary":other["summary"],"knowledge":other["knowledge"]});
            near[index].push(Neighbour {
                score,
                target: Compared::EarlierFact { earlier_fact },
                lesson,
            });
        }
    }
    let mut remaining = crate::memory::providers::generation::MAX_SESSION_INPUT_BYTES
        .saturating_sub(serde_json::to_vec(request)?.len());
    let mut targets = Vec::new();
    for (index, candidates) in near.into_iter().enumerate() {
        let mut offered = Vec::new();
        let mut lessons = Vec::new();
        for candidate in candidates {
            let size = serde_json::to_vec(&candidate.lesson)?.len()
                + if lessons.is_empty() { 24 } else { 1 };
            if size <= remaining {
                remaining -= size;
                lessons.push(candidate.lesson);
                offered.push(candidate.target);
            }
        }
        if !lessons.is_empty() {
            request["evidence"]["candidates"][index]["possible_copies"] = json!(lessons);
        }
        targets.push(offered);
    }
    Ok(targets)
}

/// The ordinal is scoped to the complete lessons actually sent for one fact.
pub(super) fn selected(q: &wire::Quality, offered: &[Compared]) -> Option<Compared> {
    if q.verdict != wire::Verdict::Approve {
        return None;
    }
    let (prefix, _) = q.reason.split_once(':')?;
    let index = prefix
        .strip_prefix("same_lesson_")?
        .parse::<usize>()
        .ok()?
        .checked_sub(1)?;
    offered.get(index).cloned()
}

/// EX-214: the offered memory the Judge says this fact changes (`changes_lesson_N:`).
/// An earlier fact of the same vote is never replaced.
pub(super) fn changed(q: &wire::Quality, offered: &[Compared]) -> Option<Target> {
    let (prefix, _) = q.reason.split_once(':')?;
    let index = prefix
        .strip_prefix("changes_lesson_")?
        .parse::<usize>()
        .ok()?
        .checked_sub(1)?;
    match offered.get(index)? {
        Compared::Memory(target) => Some(target.clone()),
        Compared::EarlierFact { .. } => None,
    }
}

pub(super) async fn confirmed(
    tx: &mut Transaction<'static, Postgres>,
    r: &Reference,
    record: &Record,
    comparison: &Compared,
    processing: Option<(Uuid, i32)>,
) -> jobs::Result<Option<Record>> {
    let target = match comparison {
        Compared::Memory(target) => target.clone(),
        Compared::EarlierFact { earlier_fact } => {
            let Some((job, ordinal)) = processing else {
                return Ok(None);
            };
            if *earlier_fact < 0 || *earlier_fact >= ordinal {
                return Ok(None);
            }
            let row: Option<(String,i64)> = sqlx::query_as(
                "SELECT v.id,v.revision FROM memory_consolidation_decisions d
                 JOIN memory_write_candidates c ON c.id=d.candidate_id AND c.binding_id=d.binding_id
                 JOIN memory_item_versions v ON v.id=c.result_id AND v.binding_id=d.binding_id
                 WHERE d.job_id=$1 AND d.ordinal=$2 AND d.binding_id=$3
                   AND d.operation='add' AND d.reason='new_fact' AND c.status='promoted'
                   AND v.is_latest AND v.payload->>'content'=c.payload#>>'{proposal,record,content}'"
            ).bind(job).bind(earlier_fact).bind(r.scope.binding_id).fetch_optional(&mut **tx).await?;
            let Some((id, revision)) = row else {
                return Ok(None);
            };
            Target { id, revision }
        }
    };
    Ok(write::current_target(tx, r, &target).await?.filter(|item| {
        applicable(item, r, &record.applicability, &record.sensitivity)
            && lesson_kind(&item.kind) == lesson_kind(&record.kind)
            && record.entity_id.is_none()
            && record.attribute_key.is_none()
            && record.valid_until.is_none()
            && record.expires_at.is_none()
    }))
}
