//! Formation metadata is evidence, never an authority or an executable action.
use super::*;
use memory_protocol::memory::formation::Knowledge;

/// Whether an admitted source holds `quote`. Capture evidence is the handoff
/// stored as JSON text, so a quote read back from it (a line break, a quotation
/// mark) appears there in its JSON-escaped spelling.
pub(super) fn holds(content: &str, quote: &str) -> bool {
    content.contains(quote)
        || serde_json::to_string(quote)
            .is_ok_and(|escaped| content.contains(&escaped[1..escaped.len() - 1]))
}

/// Bind every evidence quote to the admitted source that holds it. The quote is
/// the proof; the id only names which source it came from. Writers often cite
/// an id found inside the source body (a capture handoff carries its session's
/// own `source_id`), so a quote held by exactly one admitted source, or by the
/// one whose body names the cited id, is bound to that source's reference.
/// False when a quote is not in the admitted evidence or cannot be placed:
/// nothing is inferred and the caller drops the fact.
pub(super) fn bind_sources(f: &mut wire::Fact, s: &source::Snapshot) -> bool {
    let Some(k) = &mut f.knowledge else {
        return true;
    };
    if !k.valid() {
        return false;
    }
    for e in &mut k.evidence {
        let holding = s
            .evidence
            .iter()
            .filter(|source| holds(&source.content, &e.quote))
            .collect::<Vec<_>>();
        if holding
            .iter()
            .any(|source| source.reference.id == e.source_id)
        {
            continue;
        }
        let named = holding
            .iter()
            .filter(|source| source.content.contains(&e.source_id))
            .collect::<Vec<_>>();
        let source = match (holding.as_slice(), named.as_slice()) {
            ([only], _) => *only,
            (_, [only]) => **only,
            _ => return false,
        };
        e.source_id = source.reference.id.clone();
    }
    true
}

pub(super) fn knowledge(r: &Record) -> jobs::Result<Option<Knowledge>> {
    r.metadata
        .get("formation")
        .filter(|v| !v.is_null())
        .map(|v| {
            let k: Knowledge = serde_json::from_value(v.clone())?;
            if !k.valid() {
                return Err(jobs::Error::Invalid);
            }
            Ok(k)
        })
        .transpose()
}

pub(super) fn eligible(r: &Record, sources: &[Source]) -> bool {
    match knowledge(r) {
        Err(_) => false,
        Ok(None) => true,
        Ok(Some(k)) => {
            k.state != "proposed"
                && k.evidence.iter().all(|e| {
                    sources.iter().any(|s| {
                        s.source_id == e.source_id
                            && s.excerpt_ref
                                .as_ref()
                                .is_some_and(|text| holds(text, &e.quote))
                    })
                })
        }
    }
}

pub(in crate::memory) fn compatible(a: &Record, b: &Record) -> bool {
    a.scope_type == b.scope_type
        && a.scope_id == b.scope_id
        && a.applicability == b.applicability
        && a.sensitivity == b.sensitivity
        && a.kind == b.kind
        && a.entity_id == b.entity_id
        && a.attribute_key == b.attribute_key
        && a.valid_until == b.valid_until
        && a.expires_at == b.expires_at
        && match (knowledge(a), knowledge(b)) {
            (Ok(None), Ok(None)) => true,
            (Ok(Some(a)), Ok(Some(b))) => a.same_applicability(&b),
            _ => false,
        }
}

pub(in crate::memory) fn exact(a: &Record, b: &Record) -> bool {
    compatible(a, b)
        && a.content == b.content
        && a.title == b.title
        && a.summary == b.summary
        && a.tags == b.tags
        && a.metadata.get("formation") == b.metadata.get("formation")
}

pub(in crate::memory) fn related(a: &Record, b: &Record) -> bool {
    compatible(a, b)
        && (match (knowledge(a), knowledge(b)) {
            (Ok(Some(a)), Ok(Some(b))) => a.subject == b.subject,
            _ => false,
        } || (crate::memory::quality::criteria::memory_duplicate_identifiers_match(
            &a.content, &b.content,
        ) && reconcile::similarity(&a.content, &b.content) >= 0.92))
}

/// What happened to the evidence of a fact a live memory already states.
#[must_use]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::memory) enum Reinforced {
    /// Every source is attached to the memory (or already was).
    Attached,
    /// EX-290: the memory has no room left for these sources. Nothing was
    /// written, and trying again gives the same answer, so the caller settles
    /// the fact and records that its sources were not attached.
    SourceLimit,
}
/// Recorded when an equivalent fact is settled without attaching its sources.
pub(in crate::memory) const SOURCE_LIMIT: &str = "equivalent_source_limit";

/// Reuse an existing item ID; attach corroboration, not another fact version.
/// Source rows and derivations keep the evidence visible and in erasure closure.
pub(in crate::memory) async fn reinforce(
    tx: &mut Transaction<'static, Postgres>,
    r: &Reference,
    target: &Record,
    sources: &[Source],
    parents: &[Uuid],
) -> jobs::Result<Reinforced> {
    // Locks the memory, so concurrent proposals count its sources in turn.
    let current = write::current_target(
        tx,
        r,
        &Target {
            id: target.id.clone(),
            revision: target.revision,
        },
    )
    .await?
    .ok_or(jobs::Error::Conflict)?;
    if json!(current) != json!(target) {
        return Err(jobs::Error::Conflict);
    }
    let denied: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE tenant_id=$1 AND (lineage_id=ANY($2) OR source_incarnation=ANY($3)))")
        .bind(r.scope.tenant_id).bind(parents).bind(sources.iter().map(|s|s.incarnation_id).collect::<Vec<_>>())
        .fetch_one(&mut **tx).await?;
    if denied {
        return Err(jobs::Error::Denied);
    }
    let existing: Vec<Uuid> = sqlx::query_scalar(
        "SELECT incarnation_id FROM memory_item_sources WHERE tenant_id=$1 AND item_id=$2",
    )
    .bind(r.scope.tenant_id)
    .bind(&target.id)
    .fetch_all(&mut **tx)
    .await?;
    let additions = sources
        .iter()
        .filter(|s| !existing.contains(&s.incarnation_id))
        .collect::<Vec<_>>();
    if !additions.is_empty() && existing.len() + additions.len() > write::MAX_SOURCES {
        return Ok(Reinforced::SourceLimit);
    }
    for s in additions {
        sqlx::query("INSERT INTO memory_item_sources(tenant_id,item_id,id,incarnation_id,payload) VALUES($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING")
            .bind(r.scope.tenant_id).bind(&target.id).bind(&s.id).bind(s.incarnation_id).bind(json!(s)).execute(&mut **tx).await?;
    }
    write::derive(tx, r.scope.tenant_id, target.lineage_id, parents).await?;
    Ok(Reinforced::Attached)
}

/// Bounded pages, current applicability, and the same erasure/revocation filter
/// as consolidation. Similarity selects a judge input, never a merge verdict.
pub(super) async fn neighbour(
    tx: &mut Transaction<'static, Postgres>,
    r: &Reference,
    record: &Record,
) -> jobs::Result<Option<Record>> {
    let mut cursor: Option<String> = None;
    let mut best: Option<(Record, f64)> = None;
    loop {
        let rows: Vec<Value> = sqlx::query_scalar("SELECT v.payload FROM memory_item_versions v WHERE v.tenant_id=$1 AND v.binding_id=$2 AND v.is_latest AND v.status='active' AND v.payload IS NOT NULL AND v.sensitivity=$3 AND v.payload->'applicability'=$4 AND ($5::text IS NULL OR v.id>$5) AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences e WHERE e.tenant_id=v.tenant_id AND e.lineage_id=v.lineage_id) AND NOT EXISTS(SELECT 1 FROM memory_item_sources s WHERE s.tenant_id=v.tenant_id AND s.item_id=v.id AND (s.payload IS NULL OR coalesce(s.payload->>'revoked','false')='true' OR coalesce(s.payload#>>'{metadata,revoked}','false')='true' OR EXISTS(SELECT 1 FROM memory_item_erasure_fences e WHERE e.tenant_id=s.tenant_id AND e.source_incarnation=s.incarnation_id))) ORDER BY v.id LIMIT 200")
            .bind(r.scope.tenant_id).bind(r.scope.binding_id).bind(&record.sensitivity).bind(json!(record.applicability)).bind(&cursor).fetch_all(&mut **tx).await?;
        if rows.is_empty() {
            break;
        }
        for value in rows {
            let item: Record = serde_json::from_value(value)?;
            cursor = Some(item.id.clone());
            if !domain::policy::recallable(
                &item,
                &domain::policy::Selection {
                    business_context_id: domain::policy::business_context(&r.scope),
                    workspace_id: r.workspace_id,
                    observation_id: r.observation_id,
                    include_historical_workspaces: false,
                },
                OffsetDateTime::now_utc(),
            ) || !related(record, &item)
            {
                continue;
            }
            let score = if exact(record, &item) {
                2.0
            } else {
                reconcile::similarity(&record.content, &item.content)
            };
            if best.as_ref().is_none_or(|(_, current)| score > *current) {
                best = Some((item, score));
            }
        }
    }
    Ok(best.map(|(item, _)| item))
}

/// A delayed correction must still have the admitted evidence it was distilled
/// from. Recheck the original source family/revision, not the candidate copy.
pub(super) async fn recheck_evidence(
    tx: &mut Transaction<'static, Postgres>,
    r: &Reference,
    c: &Candidate,
) -> jobs::Result<()> {
    let row = sqlx::query("SELECT run.reference,run.snapshot,run.options,run.reflection FROM memory_consolidation_decisions d JOIN memory_consolidation_runs run ON run.job_id=d.job_id WHERE d.candidate_id=$1 AND d.binding_id=$2")
        .bind(&c.id).bind(r.scope.binding_id).fetch_optional(&mut **tx).await?;
    if let Some(row) = row {
        let reference: Reference = serde_json::from_value(row.try_get("reference")?)?;
        let options: Options = serde_json::from_value(row.try_get("options")?)?;
        let snapshot: Value = row.try_get("snapshot")?;
        if reference.scope != r.scope
            || reference.fence != r.fence
            || json!(source::load(tx, &reference, &options, row.try_get("reflection")?).await?)
                != snapshot
        {
            return Err(jobs::Error::Conflict);
        }
    }
    Ok(())
}
