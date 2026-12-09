//! Batch transport only: all selected versions and sources are still hydrated
//! and authorized, in selection order, under the original Access transaction.
use super::*;
use crate::memory::store::items::{formatted, Stored};
use sqlx::{postgres::PgRow, FromRow, Row};
use std::collections::HashMap;

pub(super) struct Batch(HashMap<String, PgRow>);

impl Batch {
    pub(super) async fn load(a: &mut Access, ids: &[&str]) -> Result<Self> {
        let sql = format!(
            "SELECT v.*,coalesce((SELECT jsonb_agg(s.payload ORDER BY s.id)
             FROM memory_item_sources s WHERE s.tenant_id=$1 AND s.item_id=v.id
             AND s.payload IS NOT NULL),'[]'::jsonb) AS sources
             FROM ({VISIBLE} AND v.id=ANY($4)) v"
        );
        let mut rows = HashMap::new();
        // Bound each transport batch without truncating the selection.
        for page in ids.chunks(64) {
            for row in sqlx::query(&sql)
                .bind(a.scope.tenant_id)
                .bind(a.scope.binding_id)
                .bind(&a.scope.sensitivities)
                .bind(page)
                .fetch_all(&mut *a.tx)
                .await?
            {
                rows.insert(row.try_get("id")?, row);
            }
        }
        Ok(Self(rows))
    }

    pub(super) fn stored(&self, id: &str) -> Result<Stored> {
        Ok(Stored::from_row(self.0.get(id).ok_or(Error::NotFound)?)?)
    }

    pub(super) async fn hydrate(&self, a: &mut Access, row: Stored) -> Result<Version> {
        let record: Record = serde_json::from_value(row.payload)?;
        a.authorize_record(&record)?;
        if let Applicability::BusinessContext { scope } = &record.applicability {
            a.business_source(scope).await?;
        }
        let sources: Value = self
            .0
            .get(&row.id)
            .ok_or(Error::NotFound)?
            .try_get("sources")?;
        Ok(Version {
            record,
            sources: serde_json::from_value(sources)?,
            recorded_until: row.recorded_until.map(formatted),
            successor_id: row.successor_id,
        })
    }
}
