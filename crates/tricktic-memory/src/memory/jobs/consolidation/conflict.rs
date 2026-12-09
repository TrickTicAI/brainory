//! EX-171: a new fact that closely resembles a current memory of the same
//! scope is compared with it by the correction judge before it is saved. A
//! confirmed contradiction replaces that memory as its next version, so the
//! old fact leaves recall and stays in history. Anything else is saved exactly
//! as it would have been without the check.
use super::*;
use crate::memory::candidates::settle;

/// Recorded on every proposal that went through the check.
pub(in crate::memory) const POLICY: &str = "tricktic.memory.conflict_check.v1";
/// Wording similarity (the local hashing space) from which a current memory is
/// compared with a new fact. The stale pair of the EX-167 baseline that is
/// close in wording scores 0.72 and is the second nearest memory; about three
/// in ten saved facts have a neighbour this close.
pub(in crate::memory) const SIMILARITY: f64 = 0.70;
/// Current memories compared in the judge's one call.
pub(in crate::memory) const TARGETS: usize = 3;
const KEY_TARGETS: &str = "targets";

/// Keep the nearest `TARGETS` memories at or above `SIMILARITY`.
pub(super) fn keep(found: &mut Vec<(Record, f64)>, item: &Record, similarity: f64) {
    if similarity < SIMILARITY {
        return;
    }
    found.push((item.clone(), similarity));
    found.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.id.cmp(&b.0.id)));
    found.truncate(TARGETS);
}

/// What consolidation records beside its decision: the exact versions to
/// compare and how the fact is saved when none of them is contradicted
/// (`safe`, `promoted` or `midband`). The proposal itself is immutable.
pub(super) fn marker(found: &[(Record, f64)], otherwise: &str) -> Value {
    json!({"policy":POLICY,"otherwise":otherwise,"targets":found.iter().map(|(item,similarity)|
        json!({"id":item.id,"revision":item.revision,"similarity":similarity})).collect::<Vec<_>>()})
}

/// The check consolidation asked for on a fact it distilled.
pub(super) struct Check {
    pub targets: Vec<Target>,
    pub otherwise: String,
}

/// None for an agent's own save and for a proposal that names its target.
pub(super) async fn load(
    tx: &mut Transaction<'static, Postgres>,
    r: &Reference,
    c: &Candidate,
) -> jobs::Result<Option<Check>> {
    if c.proposal.target.is_some() {
        return Ok(None);
    }
    let marker: Option<Value> = sqlx::query_scalar("SELECT payload->'conflict_check' FROM memory_consolidation_decisions WHERE candidate_id=$1 AND binding_id=$2 AND payload->'conflict_check'->>'policy'=$3 ORDER BY id LIMIT 1")
        .bind(&c.id).bind(r.scope.binding_id).bind(POLICY).fetch_optional(&mut **tx).await?.flatten();
    let Some(marker) = marker else {
        return Ok(None);
    };
    let otherwise = marker["otherwise"]
        .as_str()
        .filter(|o| matches!(*o, "safe" | "promoted" | "midband"))
        .ok_or(jobs::Error::Invalid)?
        .to_string();
    let targets = marker[KEY_TARGETS]
        .as_array()
        .ok_or(jobs::Error::Invalid)?
        .iter()
        .take(TARGETS)
        .map(|t| {
            Some(Target {
                id: t["id"].as_str()?.into(),
                revision: t["revision"].as_i64()?,
            })
        })
        .collect::<Option<Vec<_>>>()
        .ok_or(jobs::Error::Invalid)?;
    Ok(Some(Check { targets, otherwise }))
}

/// EX-214: whether `target` may be replaced by `record` as its next version.
/// As `formation::compatible`, except that a memory keyed to an entity and
/// attribute may be replaced by a fact that carries none (the next version
/// keeps the key, `write::replace`), and a note by a semantic fact (the next
/// version keeps the kind). Scope, applicability, sensitivity, validity and
/// the formation applicability must still match.
pub(in crate::memory) fn replaceable(record: &Record, target: &Record) -> bool {
    let mut seen = target.clone();
    if record.entity_id.is_none() && record.attribute_key.is_none() {
        seen.entity_id = None;
        seen.attribute_key = None;
    }
    if matches!(
        (record.kind.as_str(), target.kind.as_str()),
        ("semantic", "note") | ("note", "semantic")
    ) {
        seen.kind = record.kind.clone();
    }
    formation::compatible(record, &seen)
}

/// The votes that retire the compared memory: the new fact contradicts it,
/// replaces an accepted decision or records its resolution. A refinement or an
/// equivalent statement never does here; nobody asked for that memory to change.
pub(super) fn replaces(vote: &wire::Correction) -> bool {
    matches!(
        vote.relationship.as_str(),
        "contradicts" | "supersedes" | "resolves"
    ) && vote.score.is_finite()
        && vote.score >= settle::APPROVE
}

/// The most confident retiring vote, as an index into the compared memories.
pub(super) fn verdict(votes: &[wire::Correction]) -> Option<usize> {
    votes
        .iter()
        .enumerate()
        .filter(|(_, vote)| replaces(vote))
        .max_by(|a, b| a.1.score.total_cmp(&b.1.score).then_with(|| b.0.cmp(&a.0)))
        .map(|(index, _)| index)
}

/// For an agent's own save: the current memories of the same applicability
/// whose wording is close to it. Same pages and erasure filter as `neighbour`.
pub(super) async fn find(
    tx: &mut Transaction<'static, Postgres>,
    r: &Reference,
    record: &Record,
) -> jobs::Result<Vec<Record>> {
    let mut cursor: Option<String> = None;
    let mut found = vec![];
    loop {
        let rows: Vec<Value> = sqlx::query_scalar("SELECT v.payload FROM memory_item_versions v WHERE v.tenant_id=$1 AND v.binding_id=$2 AND v.is_latest AND v.status='active' AND v.payload IS NOT NULL AND v.sensitivity=$3 AND v.payload->'applicability'=$4 AND v.payload->>'kind' IN ('semantic','note') AND ($5::text IS NULL OR v.id>$5) AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences e WHERE e.tenant_id=v.tenant_id AND e.lineage_id=v.lineage_id) AND NOT EXISTS(SELECT 1 FROM memory_item_sources s WHERE s.tenant_id=v.tenant_id AND s.item_id=v.id AND (s.payload IS NULL OR coalesce(s.payload->>'revoked','false')='true' OR coalesce(s.payload#>>'{metadata,revoked}','false')='true' OR EXISTS(SELECT 1 FROM memory_item_erasure_fences e WHERE e.tenant_id=s.tenant_id AND e.source_incarnation=s.incarnation_id))) ORDER BY v.id LIMIT 200")
            .bind(r.scope.tenant_id).bind(r.scope.binding_id).bind(&record.sensitivity).bind(json!(record.applicability)).bind(&cursor).fetch_all(&mut **tx).await?;
        if rows.is_empty() {
            break;
        }
        for value in rows {
            let item: Record = serde_json::from_value(value)?;
            cursor = Some(item.id.clone());
            if !replaceable(record, &item)
                || formation::exact(record, &item)
                || item.deleted_at.is_some()
                || !domain::policy::recallable(
                    &item,
                    &domain::policy::Selection {
                        business_context_id: domain::policy::business_context(&r.scope),
                        workspace_id: r.workspace_id,
                        observation_id: r.observation_id,
                        include_historical_workspaces: false,
                    },
                    OffsetDateTime::now_utc(),
                )
            {
                continue;
            }
            let similarity = reconcile::similarity(&record.content, &item.content);
            keep(&mut found, &item, similarity);
        }
    }
    Ok(found.into_iter().map(|(item, _)| item).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn vote(relationship: &str, score: f64) -> wire::Correction {
        wire::Correction {
            relationship: relationship.into(),
            score,
            reason: String::new(),
        }
    }
    #[test]
    fn only_a_confident_contradiction_retires_a_memory_nobody_named() {
        assert!(replaces(&vote("contradicts", 0.7)));
        assert!(replaces(&vote("supersedes", 0.9)));
        assert!(replaces(&vote("resolves", 0.8)));
        for (relationship, score) in [
            ("contradicts", 0.69),
            ("refines", 0.95),
            ("equivalent", 0.95),
            ("unrelated", 0.0),
            ("unsure", 0.0),
            ("contradicts", f64::NAN),
        ] {
            assert!(!replaces(&vote(relationship, score)), "{relationship}");
        }
        assert_eq!(
            verdict(&[
                vote("refines", 0.9),
                vote("contradicts", 0.8),
                vote("supersedes", 0.95)
            ]),
            Some(2)
        );
        assert_eq!(
            verdict(&[vote("contradicts", 0.8), vote("contradicts", 0.8)]),
            Some(0)
        );
        assert_eq!(verdict(&[vote("refines", 0.9), vote("unsure", 0.0)]), None);
    }
}
