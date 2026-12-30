use super::*;
use crate::memory::{
    domain::{policy, Record},
    store::items::{Stored, VISIBLE},
};
use sqlx::FromRow;
use std::collections::HashMap;
pub(super) async fn workspace(
    a: &mut Access,
    source: Uuid,
    observation: Uuid,
) -> Result<(Observation, SourceRef, Option<Uuid>)> {
    if !a.scope.sensitivities.iter().any(|v| v == "normal") {
        return Err(Error::NotFound);
    }
    let row=sqlx::query("SELECT * FROM memory_capture_sources x WHERE x.id=$1 AND x.binding_id=$2 AND (x.actor_id=$3 OR $6) AND x.repository_id=$4 AND NOT x.erased AND NOT x.excluded AND NOT x.internal AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=$5 AND (f.lineage_id=x.lineage OR f.source_incarnation=x.incarnation)) FOR SHARE")
        .bind(source).bind(a.scope.binding_id).bind(a.scope.actor_id).bind(a.scope.repository_id).bind(a.scope.tenant_id).bind(a.scope.actor_kind==memory_protocol::memory::ActorKind::Owner).fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?;
    let o: Observation = serde_json::from_value(row.try_get("observation")?)?;
    if o.id != observation || Some(o.repository_id) != a.scope.repository_id {
        return Err(Error::Conflict);
    }
    Ok((
        o.clone(),
        SourceRef {
            family: "capture".into(),
            id: source.to_string(),
            revision: o.source_sequence,
            lineage: row.try_get("lineage")?,
            incarnation: row.try_get("incarnation")?,
        },
        if row.try_get::<Uuid, _>("actor_id")? == a.scope.actor_id {
            row.try_get("session_id")?
        } else {
            None
        },
    ))
}
/// These memories as `Access::stored` reads one, each with the incarnations of its
/// sources in the order of their ids. One that may not be read is missing.
pub(super) async fn stored(
    a: &mut Access,
    ids: &[&str],
) -> Result<HashMap<String, (Stored, Vec<Uuid>)>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    sqlx::query(&format!(
        "SELECT v.*,ARRAY(SELECT s.incarnation_id FROM memory_item_sources s WHERE s.tenant_id=$1
          AND s.item_id=v.id AND s.payload IS NOT NULL ORDER BY s.id) AS incarnations
         FROM ({VISIBLE} AND v.id=ANY($4)) v"
    ))
    .bind(a.scope.tenant_id)
    .bind(a.scope.binding_id)
    .bind(&a.scope.sensitivities)
    .bind(ids)
    .fetch_all(&mut *a.tx)
    .await?
    .iter()
    .map(|row| {
        let stored = Stored::from_row(row)?;
        Ok((stored.id.clone(), (stored, row.try_get("incarnations")?)))
    })
    .collect()
}

pub(super) async fn validate(a: &mut Access, refs: &[SourceRef], q: &ComposeRequest) -> Result<()> {
    crate::memory::clients::recall_policy::authorize_composition(a, q).await?;
    bounded::state::current(a, q).await?;
    // Everything that is one read per memory comes in two statements, whatever
    // their number (EX-295). The checks stay in the order of the sources.
    let checked: Vec<(bool, bool)> = sqlx::query_as(
        "SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE tenant_id=$1 AND (lineage_id=r.lineage OR source_incarnation=r.incarnation)),
          r.family='items' AND EXISTS(SELECT 1 FROM memory_item_sources WHERE tenant_id=$1 AND item_id=r.id AND incarnation_id=r.incarnation AND payload IS NOT NULL AND coalesce(payload->>'revoked','false')<>'true' AND coalesce(payload->'metadata'->>'revoked','false')<>'true' AND payload->>'deleted_at' IS NULL AND payload->'metadata'->>'deleted_at' IS NULL)
         FROM unnest($2::text[],$3::text[],$4::uuid[],$5::uuid[]) WITH ORDINALITY r(family,id,lineage,incarnation,n) ORDER BY r.n",
    )
    .bind(a.scope.tenant_id)
    .bind(refs.iter().map(|r| r.family.as_str()).collect::<Vec<_>>())
    .bind(refs.iter().map(|r| r.id.as_str()).collect::<Vec<_>>())
    .bind(refs.iter().map(|r| r.lineage).collect::<Vec<_>>())
    .bind(refs.iter().map(|r| r.incarnation).collect::<Vec<_>>())
    .fetch_all(&mut *a.tx)
    .await?;
    if checked.len() != refs.len() {
        return Err(Error::Unavailable);
    }
    let items: Vec<&str> = refs
        .iter()
        .filter(|r| r.family == "items")
        .map(|r| r.id.as_str())
        .collect();
    let stored = stored(a, &items).await?;
    let mut observed = None;
    for (source, (fenced, included)) in refs.iter().zip(checked) {
        if fenced {
            return Err(Error::NotFound);
        }
        match source.family.as_str() {
            "items" => {
                let (row, _) = stored.get(&source.id).ok_or(Error::NotFound)?;
                if row.lineage_id != source.lineage || row.revision != source.revision {
                    return Err(Error::Conflict);
                }
                let r: Record = serde_json::from_value(row.payload.clone())?;
                a.authorize_record(&r)?;
                if let crate::memory::domain::Applicability::BusinessContext { scope } =
                    &r.applicability
                {
                    a.business_source(scope).await?;
                }
                if !q.allowed_sensitivities.is_empty()
                    && !q.allowed_sensitivities.contains(&r.sensitivity)
                {
                    return Err(Error::NotFound);
                }
                let workspace_id = if let (Some(id), Some(o)) = (q.source_id, q.observation_id) {
                    // Its row stays locked until this access ends.
                    if observed.is_none() {
                        observed = Some(workspace(a, id, o).await?.0.workspace_id);
                    }
                    observed
                } else {
                    None
                };
                if !policy::recallable(
                    &r,
                    &policy::Selection {
                        business_context_id: policy::business_context(&a.scope),
                        workspace_id,
                        observation_id: q.observation_id,
                        include_historical_workspaces: q.include_historical_workspaces,
                    },
                    q.as_of
                        .as_deref()
                        .map(crate::memory::domain::timestamp)
                        .transpose()?
                        .unwrap_or_else(time::OffsetDateTime::now_utc),
                ) {
                    return Err(Error::NotFound);
                }
                if !included {
                    return Err(Error::NotFound);
                }
            }
            "references" => {
                let reference = memory_protocol::memory::jobs::Reference {
                    scope: a.scope.clone(),
                    fence: a.fence.clone(),
                    egress_revision: 0,
                    workspace_id: None,
                    observation_id: None,
                    purpose: memory_protocol::memory::jobs::Purpose::Recall,
                    sources: vec![source.clone()],
                };
                let row = crate::memory::reference::admit(&mut a.tx, &reference, source).await?;
                if !q.allowed_sensitivities.is_empty()
                    && !q
                        .allowed_sensitivities
                        .contains(&row.try_get::<String, _>("sensitivity")?)
                {
                    return Err(Error::NotFound);
                }
            }
            "capture" => {
                let (_, r, _) = workspace(
                    a,
                    source.id.parse().map_err(|_| Error::Invalid)?,
                    q.observation_id.ok_or(Error::Invalid)?,
                )
                .await?;
                if r != *source {
                    return Err(Error::Conflict);
                }
            }
            "context_adapters" => {
                let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_context_adapters WHERE id=$1 AND tenant_id=$2 AND binding_id=$3 AND revision=$4 AND incarnation=$5 AND lineage=$6 AND payload IS NOT NULL AND sensitivity=ANY($7))").bind(source.id.parse::<Uuid>().map_err(|_|Error::Invalid)?).bind(a.scope.tenant_id).bind(a.scope.binding_id).bind(source.revision).bind(source.incarnation).bind(source.lineage).bind(if q.allowed_sensitivities.is_empty() { &a.scope.sensitivities } else { &q.allowed_sensitivities }).fetch_one(&mut *a.tx).await?;
                if !valid {
                    return Err(Error::NotFound);
                }
            }
            _ => return Err(Error::Unavailable),
        }
    }
    Ok(())
}
pub(super) async fn load_pack(
    a: &mut Access,
    pack_id: &str,
    historical: bool,
) -> Result<(Uuid, Option<PackCopy>)> {
    load_pack_at(a, pack_id, historical, None).await
}
/// `still` is the project's number under which what the pack rests on was just
/// found unchanged, when that is not the number it was stored with.
pub(super) async fn load_pack_at(
    a: &mut Access,
    pack_id: &str,
    historical: bool,
    still: Option<i64>,
) -> Result<(Uuid, Option<PackCopy>)> {
    let row=sqlx::query("SELECT * FROM memory_context_packs WHERE pack_id=$1 AND binding_id=$2 AND actor_id=$3 FOR SHARE").bind(pack_id).bind(a.scope.binding_id).bind(a.scope.actor_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?;
    let id = row.try_get("id")?;
    let erased:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences e WHERE e.tenant_id=$1 AND (e.lineage_id=ANY($2) OR e.source_incarnation=ANY($3)))").bind(a.scope.tenant_id).bind(row.try_get::<Vec<Uuid>,_>("lineages")?).bind(row.try_get::<Vec<Uuid>,_>("incarnations")?).fetch_one(&mut *a.tx).await?;
    if erased
        || row.try_get::<Option<Value>, _>("sources")?.is_none()
        || row.try_get::<Option<Value>, _>("scope")?.is_none()
        || row.try_get::<Option<Value>, _>("fence")?.is_none()
    {
        return if historical {
            Ok((id, None))
        } else {
            Err(Error::NotFound)
        };
    };

    let Some(payload) = row.try_get::<Option<Value>, _>("payload")? else {
        return if historical {
            Ok((id, None))
        } else {
            Err(Error::NotFound)
        };
    };
    let mut copy: PackCopy = serde_json::from_value(payload)?;
    let refs: Vec<SourceRef> = serde_json::from_value(row.try_get::<Value, _>("sources")?)?;
    let current = row.try_get::<Value, _>("scope")? == json!(a.scope)
        && row.try_get::<Value, _>("fence")? == json!(a.fence)
        && (still == Some(a.snapshot) || row.try_get::<i64, _>("source_revision")? == a.snapshot)
        && row.try_get::<time::OffsetDateTime, _>("expires_at")? > time::OffsetDateTime::now_utc();

    let mut source_current = true;
    if copy.indexed_commits.is_some() {
        let commits = &copy.observed_commits;
        source_current=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_reference_sources WHERE binding_id=$1 AND repository_id=$2 AND observed=$3 AND observed_available AND NOT excluded)").bind(a.scope.binding_id).bind(a.scope.repository_id).bind(json!(commits)).fetch_one(&mut *a.tx).await?;
    }
    if let Some(revision) = copy
        .pack
        .recall_composition
        .as_ref()
        .and_then(|c| c["repository_revision"].as_str())
    {
        source_current &=
            crate::memory::retrieval::repository::current_project_revision(a, revision).await;
    }
    if !current || !source_current || validate(a, &refs, &copy.request).await.is_err() {
        return if historical {
            Ok((id, None))
        } else {
            Err(Error::Conflict)
        };
    }
    if copy.indexed_commits.is_some() {
        let recent: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_reference_sources WHERE binding_id=$1 AND repository_id=$2 AND observed_at>clock_timestamp()-interval '120 seconds' AND NOT excluded)")
            .bind(a.scope.binding_id).bind(a.scope.repository_id).fetch_one(&mut *a.tx).await?;
        if !recent
            && copy.pack.reference_snapshot.freshness_state == ReferenceFreshnessState::Current
        {
            copy.pack.reference_snapshot.freshness_state = ReferenceFreshnessState::Stale;
            copy.pack.warnings.push(
                "Reference checkout has not been observed recently; verify its anchored revision."
                    .into(),
            );
        }
    }
    Ok((id, Some(copy)))
}

pub(super) async fn replay_pack(
    a: &mut Access,
    key: &str,
    digest: &str,
) -> Result<Option<TaskContextPack>> {
    let prior: Option<(String, Option<String>)> = sqlx::query_as("SELECT pack_id,request_mac FROM memory_context_packs WHERE binding_id=$1 AND actor_id=$2 AND request_key=$3")
        .bind(a.scope.binding_id).bind(a.scope.actor_id).bind(key).fetch_optional(&mut *a.tx).await?;
    let Some((id, saved)) = prior else {
        return Ok(None);
    };
    if saved.as_deref() != Some(digest) {
        return Err(Error::Conflict);
    }
    match load_pack(a, &id, false).await {
        Ok((_, copy)) => Ok(Some(copy.ok_or(Error::NotFound)?.pack)),
        Err(Error::Conflict) => {
            // Preserve the historical pack and its delivery receipts. Only an
            // unchanged caller/policy may recompose the same request after a
            // source snapshot moved; a new body still conflicts above.
            // Reference exclusion changes have their own revision, outside the
            // item-store fence. They must not be mistaken for index publication.
            let retired = sqlx::query("UPDATE memory_context_packs p SET request_key='retired:'||p.id::text WHERE pack_id=$1 AND binding_id=$2 AND actor_id=$3 AND scope=$4 AND fence=$5 AND NOT EXISTS(SELECT 1 FROM jsonb_array_elements(p.sources) ref WHERE ref->>'family'='references' AND NOT EXISTS(SELECT 1 FROM memory_reference_sources src WHERE src.id=(ref->>'id')::uuid AND src.binding_id=p.binding_id AND src.revision=(ref->>'revision')::bigint AND src.lineage=(ref->>'lineage')::uuid AND src.incarnation=(ref->>'incarnation')::uuid AND NOT src.excluded AND src.identity IS NOT NULL))")
                .bind(&id).bind(a.scope.binding_id).bind(a.scope.actor_id)
                .bind(json!(a.scope)).bind(json!(a.fence)).execute(&mut *a.tx).await?;
            if retired.rows_affected() == 1 {
                Ok(None)
            } else {
                Err(Error::Conflict)
            }
        }
        Err(e) => Err(e),
    }
}
