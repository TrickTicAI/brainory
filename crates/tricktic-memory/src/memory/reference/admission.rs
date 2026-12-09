use super::*;
pub struct ReferenceSources;
#[async_trait::async_trait]
impl crate::memory::ports::Sources for ReferenceSources {
    async fn validate(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        r: &Reference,
        s: &SourceRef,
    ) -> jobs::Result<()> {
        admit(tx, r, s).await.map(|_| ()).map_err(Into::into)
    }
}
pub(crate) async fn admit(
    tx: &mut Transaction<'static, Postgres>,
    r: &Reference,
    s: &SourceRef,
) -> Result<sqlx::postgres::PgRow> {
    let id: Uuid = s.id.parse().map_err(|_| Error::Invalid)?;
    let row=sqlx::query("SELECT * FROM memory_reference_sources s WHERE s.id=$1 AND s.tenant_id=$2 AND s.binding_id=$3 AND s.repository_id=$4 AND s.sensitivity=ANY($5) AND NOT s.excluded AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=s.tenant_id AND (f.lineage_id=s.lineage OR f.source_incarnation=s.incarnation)) FOR SHARE")
        .bind(id).bind(r.scope.tenant_id).bind(r.scope.binding_id).bind(r.scope.repository_id).bind(&r.scope.sensitivities).fetch_optional(&mut **tx).await?.ok_or(Error::Denied)?;
    if s.family != "references"
        || s.revision != row.try_get::<i64, _>("revision")?
        || s.lineage != row.try_get::<Uuid, _>("lineage")?
        || s.incarnation != row.try_get::<Uuid, _>("incarnation")?
    {
        return Err(Error::Conflict);
    }
    // Git-derived project facts carry commits, never guess workspace applicability.
    if r.workspace_id.is_some() || r.observation_id.is_some() {
        return Err(Error::Denied);
    }
    Ok(row)
}
pub(crate) fn source(row: &sqlx::postgres::PgRow) -> Result<SourceRef> {
    Ok(SourceRef {
        family: "references".into(),
        id: row.try_get::<Uuid, _>("id")?.to_string(),
        revision: row.try_get("revision")?,
        lineage: row.try_get("lineage")?,
        incarnation: row.try_get("incarnation")?,
    })
}
