use super::*;
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tombstone {
    pub id: String,
    pub lineage_id: Uuid,
    pub revision: i64,
    pub predecessor_id: Option<String>,
    pub successor_id: Option<String>,
    pub recorded_from: String,
    pub recorded_until: Option<String>,
    pub created_at: String,
    pub status: String,
    pub sensitivity: String,
    pub applicability_key: Uuid,
    pub sources: Vec<SourceMarker>,
}
#[derive(Debug, Serialize, Deserialize, sqlx::FromRow)]
#[serde(deny_unknown_fields)]
pub struct SourceMarker {
    pub id: String,
    pub incarnation_id: Uuid,
}
impl Access {
    pub(super) async fn tombstone(&mut self, id: &str) -> Result<Tombstone> {
        use sqlx::Row;
        let r = sqlx::query(
            "SELECT * FROM memory_item_versions WHERE tenant_id=$1 AND binding_id=$2 AND id=$3",
        )
        .bind(self.scope.tenant_id)
        .bind(self.scope.binding_id)
        .bind(id)
        .fetch_one(&mut *self.tx)
        .await?;
        let sources=sqlx::query_as("SELECT id,incarnation_id FROM memory_item_sources WHERE tenant_id=$1 AND item_id=$2 ORDER BY id")
            .bind(self.scope.tenant_id).bind(id).fetch_all(&mut *self.tx).await?;
        Ok(Tombstone {
            id: id.into(),
            lineage_id: r.try_get("lineage_id")?,
            revision: r.try_get("revision")?,
            predecessor_id: r.try_get("predecessor_id")?,
            successor_id: r.try_get("successor_id")?,
            recorded_from: formatted(r.try_get("recorded_from")?),
            recorded_until: r
                .try_get::<Option<OffsetDateTime>, _>("recorded_until")?
                .map(formatted),
            created_at: formatted(r.try_get("created_at")?),
            status: r.try_get("status")?,
            sensitivity: r.try_get("sensitivity")?,
            applicability_key: r.try_get("applicability_key")?,
            sources,
        })
    }
    pub(super) async fn import_tombstone(&mut self, t: &Tombstone) -> Result<()> {
        // A restorable archive cannot supply its own trusted deletion state.
        let fenced:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE tenant_id=$1 AND binding_id=$2 AND lineage_id=$3)")
            .bind(self.scope.tenant_id).bind(self.scope.binding_id).bind(t.lineage_id).fetch_one(&mut *self.tx).await?;
        if !fenced || !self.scope.sensitivities.contains(&t.sensitivity) {
            return Err(Error::Incomplete);
        }
        sqlx::query("INSERT INTO memory_item_versions(tenant_id,binding_id,id,lineage_id,revision,predecessor_id,successor_id,recorded_from,recorded_until,created_at,is_latest,status,sensitivity,applicability_key,payload) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,NULL)")
            .bind(self.scope.tenant_id).bind(self.scope.binding_id).bind(&t.id).bind(t.lineage_id).bind(t.revision).bind(&t.predecessor_id).bind(&t.successor_id).bind(timestamp(&t.recorded_from)?).bind(t.recorded_until.as_deref().map(timestamp).transpose()?).bind(timestamp(&t.created_at)?).bind(t.recorded_until.is_none()).bind(&t.status).bind(&t.sensitivity).bind(t.applicability_key).execute(&mut *self.tx).await?;
        for s in &t.sources {
            sqlx::query("INSERT INTO memory_item_sources(tenant_id,item_id,id,incarnation_id,payload) VALUES($1,$2,$3,$4,NULL)")
                .bind(self.scope.tenant_id).bind(&t.id).bind(&s.id).bind(s.incarnation_id).execute(&mut *self.tx).await?;
        }
        Ok(())
    }
}
