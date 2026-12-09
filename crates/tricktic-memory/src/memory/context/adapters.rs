use super::*;
impl Context {
    /// Called only by a server-owned board/task adapter. Not a request route.
    /// The supplying adapter must bind legacy origin IDs, revision and permission.
    pub async fn register_adapter(
        &self,
        s: &Scope,
        f: &Fence,
        source: SourceRef,
        sensitivity: &str,
        snapshot: AdapterSnapshot,
    ) -> Result<()> {
        if source.family != "context_adapters"
            || source.revision < 1
            || source.incarnation.is_nil()
            || source.lineage.is_nil()
            || !s.sensitivities.iter().any(|v| v == sensitivity)
            || !["task", "board_unit"].contains(&snapshot.subject_kind.as_str())
            || snapshot.subject_id.is_empty()
            || snapshot.subject_id.len() > 128
            || snapshot.query.trim().is_empty()
            || snapshot.query.chars().count() > 4000
            || serde_json::to_vec(&snapshot)?.len() > 256000
            || snapshot.paths.len() > 64
            || snapshot
                .paths
                .iter()
                .any(|p| !crate::memory::reference::valid_path(p))
            || snapshot.history.len() > 100
            || snapshot.external_references.len() > 64
            || crate::memory::domain::raw_secret_signal(&serde_json::to_string(&snapshot)?)
                .is_some()
        {
            return Err(Error::Invalid);
        }
        for r in &snapshot.external_references {
            if r.origin_system.is_empty()
                || r.origin_system.len() > 64
                || r.object_type.is_empty()
                || r.object_type.len() > 64
                || r.unavailable_reason.as_ref().is_some_and(|v| v.len() > 240)
                || r.object_id.is_empty()
                || r.object_id.len() > 256
            {
                return Err(Error::Invalid);
            }
        }
        let id: Uuid = source.id.parse().map_err(|_| Error::Invalid)?;
        let mut a = self
            .store
            .access(s, f, "memory.manage_content", true)
            .await?;
        let erased: bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE tenant_id=$1 AND (lineage_id=$2 OR source_incarnation=$3))").bind(s.tenant_id).bind(source.lineage).bind(source.incarnation).fetch_one(&mut *a.tx).await?;
        if erased {
            return Err(Error::Denied);
        }
        let prior: Option<(Uuid,i64,Uuid,Uuid,String,Option<Value>)> = sqlx::query_as("SELECT id,revision,lineage,incarnation,sensitivity,payload FROM memory_context_adapters WHERE binding_id=$1 AND subject_kind=$2 AND subject_id=$3")
            .bind(s.binding_id).bind(&snapshot.subject_kind).bind(&snapshot.subject_id).fetch_optional(&mut *a.tx).await?;
        if let Some((old_id, revision, lineage, incarnation, old_sensitivity, payload)) = prior {
            if old_id == id
                && revision == source.revision
                && lineage == source.lineage
                && incarnation == source.incarnation
                && old_sensitivity == sensitivity
                && payload == Some(json!(snapshot))
            {
                return a.commit().await;
            }
            if old_id != id || lineage != source.lineage || source.revision != revision + 1 {
                return Err(Error::Conflict);
            }
        }
        sqlx::query("INSERT INTO memory_context_adapters(id,tenant_id,binding_id,subject_kind,subject_id,revision,incarnation,lineage,sensitivity,payload) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) ON CONFLICT(binding_id,subject_kind,subject_id) DO UPDATE SET revision=EXCLUDED.revision,incarnation=EXCLUDED.incarnation,sensitivity=EXCLUDED.sensitivity,payload=EXCLUDED.payload")
            .bind(id).bind(s.tenant_id).bind(s.binding_id).bind(&snapshot.subject_kind).bind(&snapshot.subject_id).bind(source.revision).bind(source.incarnation).bind(source.lineage).bind(sensitivity).bind(json!(snapshot)).execute(&mut *a.tx).await?;
        a.advance().await?;
        a.commit().await
    }
}
pub(super) async fn resolve(
    a: &mut Access,
    subject: &TaskContextSubject,
    sensitivities: &[String],
) -> Result<Option<(AdapterSnapshot, SourceRef)>> {
    let (kind, id) = match subject {
        TaskContextSubject::Task { task_id, .. } => ("task", task_id),
        TaskContextSubject::BoardUnit { unit_id, .. } => ("board_unit", unit_id),
        _ => return Ok(None),
    };
    let row=sqlx::query("SELECT * FROM memory_context_adapters x WHERE x.binding_id=$1 AND x.tenant_id=$2 AND x.subject_kind=$3 AND x.subject_id=$4 AND x.sensitivity=ANY($5) AND x.payload IS NOT NULL AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=x.tenant_id AND (f.lineage_id=x.lineage OR f.source_incarnation=x.incarnation)) FOR SHARE")
        .bind(a.scope.binding_id).bind(a.scope.tenant_id).bind(kind).bind(id).bind(if sensitivities.is_empty() { &a.scope.sensitivities } else { sensitivities }).fetch_optional(&mut *a.tx).await?;
    row.map(|r| {
        Ok((
            serde_json::from_value(r.try_get("payload")?)?,
            SourceRef {
                family: "context_adapters".into(),
                id: r.try_get::<Uuid, _>("id")?.to_string(),
                revision: r.try_get("revision")?,
                lineage: r.try_get("lineage")?,
                incarnation: r.try_get("incarnation")?,
            },
        ))
    })
    .transpose()
}
