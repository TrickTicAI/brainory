//! Rehydrate bodies from scoped sources; caller-provided document text cannot egress.
use super::*;
pub(in crate::memory) async fn hydrate(
    a: &mut Access,
    id: &str,
    selection: &Selection,
) -> Result<(domain::Record, Vec<SourceRef>)> {
    hydrate_many(a, &[id], selection)
        .await?
        .pop()
        .ok_or(Error::NotFound)
}

/// Fetch every requested version and its source incarnations together under
/// the existing grant. A missing, revoked or erased member rejects the batch.
pub(super) async fn hydrate_many(
    a: &mut Access,
    ids: &[&str],
    selection: &Selection,
) -> Result<Vec<(domain::Record, Vec<SourceRef>)>> {
    use crate::memory::store::items::VISIBLE;
    if selection.workspace_id.is_some() != selection.observation_id.is_some() {
        return Err(Error::Invalid);
    }
    let sql = format!("SELECT v.id,v.lineage_id,v.payload,src.incarnations,src.blocked
        FROM unnest($4::text[]) WITH ORDINALITY requested(id,ord)
        JOIN ({VISIBLE} AND v.id=ANY($4)) v USING(id)
        CROSS JOIN LATERAL (
            SELECT array_agg(s.incarnation_id ORDER BY s.incarnation_id) AS incarnations,
                bool_or(s.payload IS NULL OR s.payload->'revoked'='true'::jsonb
                    OR s.payload#>'{{metadata,revoked}}'='true'::jsonb
                    OR nullif(s.payload->'deleted_at','null'::jsonb) IS NOT NULL
                    OR EXISTS(SELECT 1 FROM memory_item_erasure_fences f
                              WHERE f.tenant_id=$1 AND f.source_incarnation=s.incarnation_id)) AS blocked
            FROM memory_item_sources s WHERE s.tenant_id=$1 AND s.item_id=v.id
        ) src ORDER BY requested.ord");
    let mut records = Vec::with_capacity(ids.len());
    for page in ids.chunks(64) {
        let rows = sqlx::query(&sql)
            .bind(a.scope.tenant_id)
            .bind(a.scope.binding_id)
            .bind(&a.scope.sensitivities)
            .bind(page)
            .fetch_all(&mut *a.tx)
            .await?;
        if rows.len() != page.len() {
            return Err(Error::NotFound);
        }
        for row in rows {
            let r: domain::Record = serde_json::from_value(row.try_get("payload")?)?;
            a.authorize_record(&r)?;
            if let domain::Applicability::BusinessContext { scope } = &r.applicability {
                a.business_source(scope).await?;
            }
            let incarnations = row
                .try_get::<Option<Vec<Uuid>>, _>("incarnations")?
                .unwrap_or_default();
            if !(1..=100).contains(&incarnations.len())
                || row.try_get::<Option<bool>, _>("blocked")? == Some(true)
                || r.id != row.try_get::<String, _>("id")?
                || r.lineage_id != row.try_get::<Uuid, _>("lineage_id")?
                || !domain::policy::recallable(
                    &r,
                    &domain::policy::Selection {
                        business_context_id: crate::memory::domain::policy::business_context(
                            &a.scope,
                        ),
                        workspace_id: selection.workspace_id,
                        observation_id: selection.observation_id,
                        include_historical_workspaces: false,
                    },
                    time::OffsetDateTime::now_utc(),
                )
            {
                return Err(Error::Denied);
            }
            let refs = incarnations
                .into_iter()
                .map(|incarnation| SourceRef {
                    family: "items".into(),
                    id: r.id.clone(),
                    revision: r.revision,
                    lineage: r.lineage_id,
                    incarnation,
                })
                .collect();
            records.push((r, refs));
        }
    }
    Ok(records)
}
pub(in crate::memory) async fn verify(
    a: &mut Access,
    refs: &[SourceRef],
    selection: &Selection,
) -> Result<()> {
    verified_records(a, refs, selection).await.map(|_| ())
}

// Reuse this transaction's verified hydration when validating provider text.
// Do not carry it across a transaction or skip a subsequent liveness check.
pub(in crate::memory) async fn verified_records(
    a: &mut Access,
    refs: &[SourceRef],
    selection: &Selection,
) -> Result<Vec<domain::Record>> {
    let ids = refs
        .iter()
        .map(|r| &r.id)
        .collect::<std::collections::BTreeSet<_>>();
    if ids.is_empty() || ids.len() > 500 {
        return Err(Error::Invalid);
    }
    let mut records = Vec::with_capacity(ids.len());
    let ids = ids.into_iter().map(String::as_str).collect::<Vec<_>>();
    for (record, actual) in hydrate_many(a, &ids, selection).await? {
        let expected = refs
            .iter()
            .filter(|r| r.id == record.id)
            .collect::<Vec<_>>();
        if actual.len() != expected.len() || actual.iter().any(|r| !expected.contains(&r)) {
            return Err(Error::Conflict);
        }
        records.push(record);
    }
    Ok(records)
}
/// Scoring preview only: original content and injected text stay intact.
pub(crate) fn text(r: &domain::Record) -> String {
    format!(
        "{}\n{}\n{}",
        r.title.trim(),
        r.summary.trim(),
        r.content.trim()
    )
    .chars()
    .take(1000)
    .collect()
}

pub(in crate::memory) fn text_for_query(query: &str, r: &domain::Record) -> String {
    format!(
        "Identifier match: {}\n{}",
        crate::memory::retrieval::identifiers::match_record(query, r).label(),
        text(r)
    )
    .chars()
    .take(1000)
    .collect()
}
