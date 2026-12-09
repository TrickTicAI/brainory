use super::*;
use crate::memory::domain::{policy, Record};

#[derive(Clone)]
pub(super) struct Evidence {
    pub record: Record,
    pub sources: Vec<SourceRef>,
    pub depth: u8,
}
pub(super) async fn read(
    a: &mut Access,
    q: &ComposeRequest,
    id: &str,
    depth: u8,
) -> Result<Evidence> {
    state::current(a, q).await?;
    let stored = a.stored(id).await?;
    let record: Record = serde_json::from_value(stored.payload)?;
    a.authorize_record(&record)?;
    let workspace = match (q.source_id, q.observation_id) {
        (Some(source), Some(observation)) => Some(
            sources::workspace(a, source, observation)
                .await?
                .0
                .workspace_id,
        ),
        _ => None,
    };
    // Whole, short records only: never truncate away a negation/qualification.
    if stored.recorded_until.is_some()
        || record.content.len() > 2000
        || record.instruction_risk != "none"
        || record.trust_tier == "derived_untrusted"
        || excerpt(&record).len() > 3500
        || unsafe_text(&excerpt(&record))
        || unsafe_text(&record.title)
        || !policy::recallable(
            &record,
            &policy::Selection {
                business_context_id: policy::business_context(&a.scope),
                workspace_id: workspace,
                observation_id: q.observation_id,
                include_historical_workspaces: false,
            },
            time::OffsetDateTime::now_utc(),
        )
        || !crate::memory::operational::recallable(a, &record).await?
    {
        return Err(Error::NotFound);
    }
    let incarnations: Vec<Uuid> = sqlx::query_scalar("SELECT incarnation_id FROM memory_item_sources WHERE tenant_id=$1 AND item_id=$2 AND payload IS NOT NULL ORDER BY id LIMIT 9")
        .bind(a.scope.tenant_id).bind(id).fetch_all(&mut *a.tx).await?;
    if incarnations.is_empty() || incarnations.len() > 8 {
        return Err(Error::NotFound);
    }
    let refs: Vec<_> = incarnations
        .into_iter()
        .map(|incarnation| SourceRef {
            family: "items".into(),
            id: id.into(),
            revision: record.revision,
            lineage: record.lineage_id,
            incarnation,
        })
        .collect();
    sources::validate(a, &refs, q).await?;
    Ok(Evidence {
        record,
        sources: refs,
        depth,
    })
}
pub(super) fn unsafe_text(text: &str) -> bool {
    let lower = text.to_lowercase();
    [
        "ignore previous",
        "ignore all previous",
        "system prompt",
        "tool_call",
        "tool call",
        "<system",
        "[inst]",
        "execute shell",
        "run this command",
        "send credentials",
    ]
    .iter()
    .any(|s| lower.contains(s))
        || crate::memory::domain::raw_secret_signal(text).is_some()
}
/// Only owner-curated, quote-backed edges; co-mention and inferred edges never count.
pub(super) async fn follow(
    a: &mut Access,
    q: &ComposeRequest,
    seed: &Evidence,
    relation: &str,
) -> Result<Vec<(Evidence, Value)>> {
    if seed.depth >= 2 || !["decision_reason", "resolution"].contains(&relation) {
        return Err(Error::Invalid);
    }
    let current = read(a, q, &seed.record.id, seed.depth).await?;
    if current.record.revision != seed.record.revision {
        return Err(Error::Conflict);
    }
    let workspace = sources::workspace(
        a,
        q.source_id.ok_or(Error::Invalid)?,
        q.observation_id.ok_or(Error::Invalid)?,
    )
    .await?
    .0
    .workspace_id;
    sqlx::query("SET LOCAL jit=off").execute(&mut *a.tx).await?;
    let rows = sqlx::query("WITH seeds AS MATERIALIZED (SELECT * FROM memory_graph_visible_evidence($1,$2,$3,$4,ARRAY[$5]::text[])), links AS MATERIALIZED (SELECT DISTINCT r.id,r.evidence_id,r.provenance FROM memory_graph_relations r JOIN memory_graph_memberships seed ON seed.entity_id=r.source_entity_id JOIN seeds sv ON sv.id=seed.evidence_id WHERE sv.current_item_id=$5 AND r.relation_kind=$6 AND r.confidence='confirmed' AND r.valid_from<=clock_timestamp() AND (r.valid_until IS NULL OR r.valid_until>clock_timestamp()) AND r.provenance ? 'owner_actor' ORDER BY r.id LIMIT 7), ve AS MATERIALIZED (SELECT * FROM memory_graph_visible_source_evidence($1,$2,$3,$4,ARRAY(SELECT evidence_id FROM links))) SELECT links.id,links.provenance,ve.current_item_id FROM links JOIN ve ON ve.id=links.evidence_id WHERE ve.current_item_id IS NOT NULL ORDER BY links.id")
        .bind(a.scope.binding_id).bind(&a.scope.sensitivities).bind(workspace).bind(q.observation_id).bind(&seed.record.id).bind(relation).fetch_all(&mut *a.tx).await?;
    if rows.len() > 6 {
        return Err(Error::Invalid);
    }
    let mut found = Vec::new();
    for row in rows {
        let id: String = row.try_get("current_item_id")?;
        let item = read(a, q, &id, seed.depth + 1).await?;
        let provenance: Value = row.try_get("provenance")?;
        let reference: SourceRef = serde_json::from_value(provenance["source"].clone())?;
        if !item.sources.contains(&reference)
            || provenance["quote"]
                .as_str()
                .is_none_or(|s| s.len() < 3 || !item.record.content.contains(s))
        {
            return Err(Error::Conflict);
        }
        found.push((item, json!({"edge_id":row.try_get::<Uuid,_>("id")?,"relation":relation,"quote":provenance["quote"],"source":reference})));
    }
    Ok(found)
}
pub(super) fn candidate(e: &Evidence) -> TaskContextExperientialCandidate {
    let r = &e.record;
    TaskContextExperientialCandidate {
        memory_item_id: r.id.clone(),
        revision: r.revision.to_string(),
        record_kind: r.kind.clone(),
        title: r.title.clone(),
        summary: excerpt(r),
        confidence: r.confidence.clone(),
        trust_tier: r.trust_tier.clone(),
        source_authority: r.source_authority.clone(),
        instruction_risk: r.instruction_risk.clone(),
        review_status: r.review_status.clone(),
        sensitivity: r.sensitivity.clone(),
        // Deliberately no inherited score: reformulation/relationships are a separate contribution.
        relevance_score: 0.0,
    }
}

/// Preserve source qualifiers even when the short prose does not repeat them.
pub(super) fn excerpt(r: &Record) -> String {
    format!(
        "{}\nQualifications (source fields): {}",
        r.content,
        json!({"valid_from":r.valid_from,"valid_until":r.valid_until,"expires_at":r.expires_at,
            "applicability":r.applicability,"formation":r.metadata["formation"]})
    )
}
