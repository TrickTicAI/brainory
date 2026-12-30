//! Only metadata is checkpointed; source bodies are hydrated under current gates.
use super::*;

pub(super) const MAX_ITEMS: usize = 10_000;
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Source {
    pub id: String,
    pub revision: i64,
    pub lineage: Uuid,
    pub incarnations: Vec<Uuid>,
    pub applicability: Value,
    pub sensitivity: String,
    pub refs: Vec<SourceRef>,
    pub bytes: u64,
    pub content_mac: String,
}
pub(super) fn text(r: &Record) -> String {
    format!("{}\n{}\n{}", r.title, r.summary, r.content)
}
/// The embedding adapters' input bound. Larger items are never truncated or
/// split here; they stay out of the vector space and remain lexical-only.
pub(super) const MAX_TEXT_BYTES: u64 = 8192;
pub(super) fn oversized(s: &Source) -> bool {
    s.bytes > MAX_TEXT_BYTES
}
pub(super) fn validate_selection(s: &Selection) -> Result<()> {
    if s.workspace_id.is_some() != s.observation_id.is_some()
        || s.item_ids.len() > MAX_ITEMS
        || s.item_ids.iter().any(|s| s.is_empty() || s.len() > 256)
        || s.item_ids
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            != s.item_ids.len()
    {
        return Err(Error::Invalid);
    }
    Ok(())
}
pub(super) async fn manifest(
    a: &mut Access,
    selection: &Selection,
) -> Result<Vec<(Source, Record)>> {
    validate_selection(selection)?;
    // Named memories are looked up by their lineage. As one condition with "or
    // all of them", every recheck of a single memory read the whole project.
    let named = if selection.item_ids.is_empty() {
        "cardinality($4::text[])=0"
    } else {
        "v.lineage_id=ANY(ARRAY(SELECT lineage_id FROM memory_item_versions WHERE tenant_id=$1 AND binding_id=$2 AND id=ANY($4::text[])))"
    };
    let rows: Vec<Value> = sqlx::query_scalar(&format!("SELECT payload FROM ({VISIBLE} AND v.is_latest AND v.status='active' AND {named}) v ORDER BY id LIMIT 10001"))
        .bind(a.scope.tenant_id).bind(a.scope.binding_id).bind(&a.scope.sensitivities).bind(&selection.item_ids).fetch_all(&mut *a.tx).await?;
    if rows.len() > MAX_ITEMS {
        return Err(Error::Quota);
    }
    let mut result = Vec::new();
    for value in rows {
        let record: Record = serde_json::from_value(value)?;
        a.authorize_record(&record)?;
        if let domain::Applicability::BusinessContext { scope } = &record.applicability {
            a.business_source(scope).await?;
        }
        if !domain::policy::recallable(
            &record,
            &domain::policy::Selection {
                business_context_id: crate::memory::domain::policy::business_context(&a.scope),
                workspace_id: selection.workspace_id,
                observation_id: selection.observation_id,
                include_historical_workspaces: false,
            },
            time::OffsetDateTime::now_utc(),
        ) {
            continue;
        }
        if let Some(source) = metadata(a, &record).await? {
            result.push((source, record));
        }
    }
    Ok(result)
}
async fn metadata(a: &mut Access, r: &Record) -> Result<Option<Source>> {
    let rows: Vec<(Uuid, Option<Value>)> = sqlx::query_as("SELECT incarnation_id,payload FROM memory_item_sources WHERE tenant_id=$1 AND item_id=$2 ORDER BY incarnation_id")
        .bind(a.scope.tenant_id).bind(&r.id).fetch_all(&mut *a.tx).await?;
    if rows.len() > 100 {
        return Err(Error::Quota);
    }
    if rows.is_empty() {
        return Ok(None);
    }
    let incarnations: Vec<Uuid> = rows.iter().map(|r| r.0).collect();
    let erased: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE tenant_id=$1 AND (lineage_id=$2 OR source_incarnation=ANY($3)))")
        .bind(a.scope.tenant_id).bind(r.lineage_id).bind(&incarnations).fetch_one(&mut *a.tx).await?;
    if erased
        || rows.iter().any(|(_, p)| {
            p.as_ref().is_none_or(|v| {
                v["revoked"] == true
                    || v["metadata"]["revoked"] == true
                    || v.get("deleted_at").is_some_and(|v| !v.is_null())
            })
        })
    {
        return Ok(None);
    }
    Ok(Some(Source {
        id: r.id.clone(),
        revision: r.revision,
        lineage: r.lineage_id,
        refs: incarnations
            .iter()
            .map(|i| SourceRef {
                family: "items".into(),
                id: r.id.clone(),
                revision: r.revision,
                lineage: r.lineage_id,
                incarnation: *i,
            })
            .collect(),
        incarnations,
        applicability: serde_json::to_value(&r.applicability)?,
        sensitivity: r.sensitivity.clone(),
        bytes: text(r).len() as u64,
        content_mac: mac(a.secret, &serde_json::to_value(r)?)?,
    }))
}
pub(super) async fn one(
    a: &mut Access,
    expected: &Source,
    selection: &Selection,
) -> Result<Record> {
    let mut s = selection.clone();
    s.item_ids = vec![expected.id.clone()];
    let mut sources = manifest(a, &s).await?;
    let (actual, record) = sources.pop().ok_or(Error::NotFound)?;
    if &actual != expected {
        return Err(Error::Conflict);
    }
    Ok(record)
}
pub(super) async fn indexed(
    a: &mut Access,
    source: &Source,
    space: &memory_protocol::memory::retrieval::ModelSpace,
) -> Result<bool> {
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_retrieval_vectors v JOIN memory_embedding_vector_lineage l ON (l.tenant_id,l.item_id,l.model_space)=(v.tenant_id,v.item_id,v.model_space) WHERE v.tenant_id=$1 AND v.item_id=$2 AND v.item_revision=$3 AND v.model_space=$4 AND l.item_revision=v.item_revision AND l.lineage=$10 AND l.binding_id=$11 AND l.incarnations=$5 AND l.applicability=$6 AND (l.policy_epochs,l.permission_revision,l.deletion_watermark)=($7,$8,$9))")
        .bind(a.scope.tenant_id).bind(&source.id).bind(source.revision).bind(serde_json::to_value(space)?).bind(&source.incarnations).bind(&source.applicability).bind(&a.fence.policy_epochs).bind(a.fence.permission_revision).bind(a.fence.deletion_watermark).bind(source.lineage).bind(a.scope.binding_id).fetch_one(&mut *a.tx).await?)
}
