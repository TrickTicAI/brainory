use super::*;
use crate::memory::{reference::parser as index, retrieval::rank};
use std::collections::{BTreeMap, BTreeSet};
/// The published index and the observed commits it is compared with. The entries
/// of an index never change; a new one has a new id.
#[derive(PartialEq)]
pub(super) struct Published {
    id: Uuid,
    observed: Option<Value>,
    available: bool,
}
fn mark(row: &sqlx::postgres::PgRow) -> Result<Published> {
    Ok(Published {
        id: row.try_get("id")?,
        observed: row.try_get("observed")?,
        available: row.try_get("observed_available")?,
    })
}
async fn index_row(a: &mut Access, q: &ComposeRequest) -> Result<Option<sqlx::postgres::PgRow>> {
    Ok(sqlx::query(&format!("SELECT p.id,p.commits,p.indexed_at,p.sections,p.source_revision,p.lineage,p.incarnation,s.id AS source_id,s.observed,s.observed_available,s.observed_at>clock_timestamp()-interval '120 seconds' AS recent {} AND p.published FOR SHARE OF p,s",crate::memory::reference::family::VISIBLE))
        .bind(a.scope.binding_id).bind(a.scope.tenant_id).bind(a.scope.repository_id).bind(if q.allowed_sensitivities.is_empty() { &a.scope.sensitivities } else { &q.allowed_sensitivities }).fetch_optional(&mut *a.tx).await?)
}
pub(super) async fn published(a: &mut Access, q: &ComposeRequest) -> Result<Option<Published>> {
    index_row(a, q).await?.as_ref().map(mark).transpose()
}
pub(super) struct ReferenceInput {
    pub published: Option<Published>,
    pub snapshot: TaskContextReferenceSnapshotInput,
    pub source: Option<SourceRef>,
    pub candidates: Vec<TaskContextReferenceCandidate>,
    pub edges: Vec<TaskContextReferenceEdge>,
    pub indexed_commits: Option<crate::memory::reference::Commits>,
    pub observed_commits: Option<crate::memory::reference::Commits>,
}
pub(super) async fn reference_input(
    a: &mut Access,
    q: &ComposeRequest,
    o: Option<&Observation>,
) -> Result<ReferenceInput> {
    let mut input = TaskContextReferenceSnapshotInput {
        derived_from_commit: None,
        head_commit: o.and_then(|o| o.commit_oid.clone()),
        indexed_at: None,
        freshness_state: ReferenceFreshnessState::Unavailable,
        section_states: BTreeMap::new(),
    };
    let row = index_row(a, q).await?;
    let Some(row) = row else {
        return Ok(ReferenceInput {
            published: None,
            snapshot: input,
            source: None,
            candidates: vec![],
            edges: vec![],
            indexed_commits: None,
            observed_commits: None,
        });
    };
    let commits: crate::memory::reference::Commits =
        serde_json::from_value(row.try_get("commits")?)?;
    input.derived_from_commit = Some(commits.main.clone());
    input.indexed_at = Some(
        row.try_get::<time::OffsetDateTime, _>("indexed_at")?
            .format(&time::format_description::well_known::Rfc3339)
            .map_err(|_| Error::Invalid)?,
    );
    let sections: Value = row.try_get("sections")?;
    for s in sections.as_array().ok_or(Error::Invalid)? {
        let kind: index::ReferenceIndexKind = serde_json::from_value(s["kind"].clone())?;
        input.section_states.insert(
            index_kind(kind),
            match s["status"].as_str() {
                Some("complete") => ReferenceIndexState::Complete,
                Some("partial") => ReferenceIndexState::Partial,
                _ => ReferenceIndexState::Unavailable,
            },
        );
    }
    let observed_commits: Option<crate::memory::reference::Commits> = row
        .try_get::<Option<Value>, _>("observed")?
        .map(serde_json::from_value)
        .transpose()?;
    let available: bool = row.try_get("observed_available")?;
    let fresh = row.try_get::<Option<bool>, _>("recent")?.unwrap_or(false)
        && row.try_get::<Option<Value>, _>("observed")?.as_ref() == Some(&json!(commits))
        && o.is_none_or(|o| o.commit_oid.as_ref() == Some(&commits.main) && !o.dirty);
    input.freshness_state = if !available {
        ReferenceFreshnessState::Unavailable
    } else if !fresh {
        ReferenceFreshnessState::Stale
    } else if input
        .section_states
        .values()
        .any(|s| *s != ReferenceIndexState::Complete)
    {
        ReferenceFreshnessState::Partial
    } else {
        ReferenceFreshnessState::Current
    };
    let source = SourceRef {
        family: "references".into(),
        id: row.try_get::<Uuid, _>("source_id")?.to_string(),
        revision: row.try_get("source_revision")?,
        lineage: row.try_get("lineage")?,
        incarnation: row.try_get("incarnation")?,
    };
    let snapshot: Uuid = row.try_get("id")?;
    // Bound authority work, never fetch Git or filesystem paths while composing.
    let mut rows:Vec<Value>=sqlx::query_scalar("SELECT payload FROM memory_reference_entries WHERE snapshot_id=$1 AND kind='row' ORDER BY CASE WHEN payload->'metadata'->>'unit_id'=$2 THEN 0 ELSE 1 END,key LIMIT 2001").bind(snapshot).bind(match &q.subject { TaskContextSubject::BoardUnit { unit_id,.. } => unit_id.as_str(), _ => "" }).fetch_all(&mut *a.tx).await?;
    let mut capped = rows.len() > 2000;
    rows.truncate(2000);
    let mut candidates = vec![];
    for payload in rows {
        let r: index::ReferenceRow = serde_json::from_value(payload)?;
        let exact = matches!(&q.subject,TaskContextSubject::BoardUnit{unit_id,..} if r.metadata["unit_id"]==*unit_id);
        let hinted = q
            .subject
            .path_hints()
            .iter()
            .any(|p| r.anchor.path.starts_with(p));
        let score = if exact {
            1.0
        } else if hinted {
            0.95
        } else {
            rank::normalize_memory_text_relevance_score(rank::memory_text_relevance_score(
                &q.subject.retrieval_text(),
                &r.title,
                &r.summary,
                &r.anchor.path,
            ))
        };
        if score < TASK_CONTEXT_REFERENCE_MIN_RELEVANCE {
            continue;
        }
        let kind = match r.source_kind {
            index::ReferenceSourceKind::Module => ReferenceCandidateKind::Module,
            index::ReferenceSourceKind::ApiRoute => ReferenceCandidateKind::ApiRoute,
            index::ReferenceSourceKind::DatabaseTable => ReferenceCandidateKind::DatabaseTable,
            index::ReferenceSourceKind::DatabaseColumn => ReferenceCandidateKind::DatabaseColumn,
            index::ReferenceSourceKind::DatabaseForeignKey => {
                ReferenceCandidateKind::DatabaseForeignKey
            }
            index::ReferenceSourceKind::Contract => ReferenceCandidateKind::Contract,
            index::ReferenceSourceKind::ContractSymbol => ReferenceCandidateKind::ContractSymbol,
            index::ReferenceSourceKind::Decision => ReferenceCandidateKind::Decision,
            index::ReferenceSourceKind::Document => ReferenceCandidateKind::Document,
            index::ReferenceSourceKind::BoardUnit => ReferenceCandidateKind::BoardUnit,
            index::ReferenceSourceKind::PullRequest => ReferenceCandidateKind::PullRequest,
            index::ReferenceSourceKind::Run => ReferenceCandidateKind::Run,
        };
        candidates.push(TaskContextReferenceCandidate {
            id: r.id,
            index_kind: index_kind(r.index_kind),
            source_kind: kind,
            source_ref: r.source_ref,
            source_revision: r.source_revision,
            derived_from_commit: r.derived_from_commit,
            path: r.anchor.path,
            line_start: r.anchor.line_start,
            line_end: r.anchor.line_end,
            title: r.title,
            summary: r.summary,
            metadata: r.metadata,
            relevance_score: score,
        });
    }
    candidates.sort_by(|a, b| {
        b.relevance_score
            .total_cmp(&a.relevance_score)
            .then(a.id.cmp(&b.id))
    });
    candidates.truncate(256);
    let selected: BTreeSet<_> = candidates.iter().map(|c| c.source_ref.as_str()).collect();
    let mut rows:Vec<Value>=sqlx::query_scalar("SELECT payload FROM memory_reference_entries WHERE snapshot_id=$1 AND kind='edge' ORDER BY key LIMIT 2001").bind(snapshot).fetch_all(&mut *a.tx).await?;
    capped |= rows.len() > 2000;
    rows.truncate(2000);
    if capped {
        for state in input.section_states.values_mut() {
            if *state == ReferenceIndexState::Complete {
                *state = ReferenceIndexState::Partial;
            }
        }
        if input.freshness_state == ReferenceFreshnessState::Current {
            input.freshness_state = ReferenceFreshnessState::Partial;
        }
    }
    let mut edges = vec![];
    for v in rows {
        let e: index::ReferenceEdge = serde_json::from_value(v)?;
        if selected.contains(e.from_ref.as_str()) && selected.contains(e.to_ref.as_str()) {
            edges.push(TaskContextReferenceEdge {
                edge_kind: e.edge_kind,
                from_ref: e.from_ref,
                to_ref: e.to_ref,
                derived_from_commit: e.derived_from_commit,
            });
        }
    }
    Ok(ReferenceInput {
        published: Some(mark(&row)?),
        snapshot: input,
        source: Some(source),
        candidates,
        edges,
        indexed_commits: Some(commits),
        observed_commits,
    })
}
fn index_kind(k: index::ReferenceIndexKind) -> ReferenceIndexKind {
    match k {
        index::ReferenceIndexKind::Repository => ReferenceIndexKind::Repository,
        index::ReferenceIndexKind::Api => ReferenceIndexKind::Api,
        index::ReferenceIndexKind::Database => ReferenceIndexKind::Database,
        index::ReferenceIndexKind::Contracts => ReferenceIndexKind::Contracts,
        index::ReferenceIndexKind::Decisions => ReferenceIndexKind::Decisions,
        index::ReferenceIndexKind::Board => ReferenceIndexKind::Board,
        index::ReferenceIndexKind::History => ReferenceIndexKind::History,
    }
}
