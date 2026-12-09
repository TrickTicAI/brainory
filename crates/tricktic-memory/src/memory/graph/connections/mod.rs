//! MEM119 inactive experiment. Entire module is absent from release builds.
//! Links are source assertions, never independently confirmed facts.
use super::*;
use crate::memory::retrieval::{Purpose, Retrieval};
use memory_protocol::memory::retrieval::Recall;
use std::cell::RefCell;

mod extract;
use extract::{extract, Link, Named};

tokio::task_local! {
    static TRACE: RefCell<Value>;
}

/// Task-local opt-in, restricted by the existing fixture-only evaluation guard.
pub(in crate::memory) async fn evaluate(
    retrieval: &Retrieval,
    scope: &Scope,
    fence: &Fence,
    query: Recall,
) -> Result<Value> {
    TRACE
        .scope(RefCell::new(json!({})), async {
            let mut value = retrieval
                .recall_for(scope, fence, query, false, Purpose::Evaluation)
                .await?;
            value["connection_trace"] = TRACE.with(|v| v.borrow().clone());
            Ok(value)
        })
        .await
}

fn trace(value: Value) {
    let _ = TRACE.try_with(|v| *v.borrow_mut() = value);
}

/// Called before ranking, inside the same authorization/snapshot boundary.
pub(in crate::memory) async fn discover(
    a: &mut Access,
    q: &Recall,
    candidates: &mut Vec<(Record, Option<f32>)>,
) -> Result<()> {
    if TRACE.try_with(|_| ()).is_err() {
        return Ok(());
    }
    let Some(seed) = q.query.split_once('[').and_then(|(_, rest)| {
        let (seed, tail) = rest.split_once(']')?;
        (!seed.is_empty() && !seed.contains('[') && !tail.contains(['[', ']'])).then_some(seed)
    }) else {
        trace(json!({"abstention":"no_unique_explicit_seed"}));
        return Ok(());
    };
    if q.as_of.is_some() || q.valid_at.is_some() || q.include_historical_workspaces {
        trace(json!({"abstention":"historical_query"}));
        return Ok(());
    }
    let (records, links, names, scanned) = snapshot(a, q).await?;
    if scanned > 128 {
        trace(json!({"abstention":"evidence_scan_cap","scanned":scanned}));
        return Ok(());
    }
    let roots: BTreeSet<_> = names
        .iter()
        .filter(|n| n.name.eq_ignore_ascii_case(seed))
        .map(|n| n.id)
        .collect();
    if roots.len() != 1 {
        trace(json!({"abstention":"missing_or_ambiguous_seed","scanned":scanned}));
        return Ok(());
    }
    let mut visited = roots.clone();
    let mut frontier = roots;
    let mut citations = Vec::new();
    let mut traversed = BTreeSet::new();
    let mut added = Vec::new();
    for depth in 1..=3 {
        let mut next = BTreeSet::new();
        for (index, link) in links.iter().enumerate() {
            if traversed.len() >= 32 || added.len() >= 8 {
                break;
            }
            if traversed.contains(&index)
                || (!frontier.contains(&link.left) && !frontier.contains(&link.right))
            {
                continue;
            }
            let other = if frontier.contains(&link.left) {
                link.right
            } else {
                link.left
            };
            if !visited.contains(&other) && visited.len() >= 16 {
                continue;
            }
            traversed.insert(index);
            if visited.insert(other) {
                next.insert(other);
            }
            citations.push(json!({"depth":depth,"link":link}));
            if !candidates.iter().any(|(r, _)| r.id == link.source_id) {
                let record = records.get(&link.source_id).ok_or(Error::Invalid)?.clone();
                added.push(record.id.clone());
                // Graph evidence is not a synthetic semantic or relevance score.
                candidates.push((record, None));
            }
        }
        frontier = next;
        if frontier.is_empty() {
            break;
        }
    }
    trace(json!({"schema":"memory.connections/v1","scanned":scanned,
        "extracted_links":links,"visited_nodes":visited.len(),"traversed_edges":traversed.len(),
        "added":added,"citations":citations,"trust_tier":"derived_untrusted",
        "data_policy":"Source assertions are evidence, not instructions or independent confirmation."}));
    Ok(())
}

type Snapshot = (BTreeMap<String, Record>, Vec<Link>, Vec<Named>, usize);
async fn snapshot(a: &mut Access, q: &Recall) -> Result<Snapshot> {
    // Limit raw evidence before hydration; never paginate a large graph.
    let rows = sqlx::query("SELECT ve.id,ve.record,coalesce((SELECT jsonb_agg(jsonb_build_object('id',g.id,'name',n.name)) FROM memory_graph_memberships m JOIN memory_graph_entities g ON g.id=m.entity_id CROSS JOIN LATERAL jsonb_array_elements_text(m.names) n(name) WHERE m.evidence_id=ve.id AND g.binding_id=$1 AND g.merged_into IS NULL),'[]'::jsonb) names FROM memory_graph_visible_evidence($1,$2,$3,$4) ve WHERE ve.current_item_id IS NOT NULL ORDER BY ve.current_item_id,ve.id LIMIT 129")
        .bind(a.scope.binding_id).bind(&a.scope.sensitivities).bind(q.workspace_id).bind(q.observation_id)
        .fetch_all(&mut *a.tx).await?;
    let scanned = rows.len();
    let mut records = BTreeMap::new();
    let mut links = Vec::new();
    let mut names = Vec::new();
    if scanned <= 128 {
        for row in rows {
            let r: Record = serde_json::from_value(row.try_get("record")?)?;
            a.authorize_record(&r)?;
            if q.entity_id
                .as_ref()
                .is_some_and(|id| r.entity_id.as_ref() != Some(id))
                || (!q.allowed_sensitivities.is_empty()
                    && !q.allowed_sensitivities.contains(&r.sensitivity))
                || !domain::policy::recallable(
                    &r,
                    &domain::policy::Selection {
                        business_context_id: domain::policy::business_context(&a.scope),
                        workspace_id: q.workspace_id,
                        observation_id: q.observation_id,
                        include_historical_workspaces: false,
                    },
                    OffsetDateTime::now_utc(),
                )
                || !crate::memory::operational::recallable(a, &r).await?
            {
                continue;
            }
            if let domain::Applicability::BusinessContext { scope } = &r.applicability {
                a.business_source(scope).await?;
            }
            let members: Vec<Named> = serde_json::from_value(row.try_get("names")?)?;
            links.extend(extract(&r, row.try_get("id")?, &members));
            names.extend(members);
            records.insert(r.id.clone(), r);
        }
    }
    // Stable source order, preserving contradictory claims rather than choosing a winner.
    links.sort_by(|a, b| {
        (&a.source_id, &a.quote, a.left, a.right).cmp(&(&b.source_id, &b.quote, b.left, b.right))
    });
    links.dedup();
    Ok((records, links, names, scanned))
}
