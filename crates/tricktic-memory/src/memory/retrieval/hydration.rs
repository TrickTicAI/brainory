//! Batch transport only: all selected versions and sources are still hydrated
//! and authorized, in selection order, under the original Access transaction.
use super::*;
use crate::memory::store::items::{formatted, Stored};
use sqlx::{postgres::PgRow, FromRow, Row};
use std::collections::HashMap;

pub(super) struct Batch(HashMap<String, PgRow>);

impl Batch {
    #[cfg(test)]
    pub(super) async fn load(a: &mut Access, ids: &[&str]) -> Result<Self> {
        Self::with_omitted(a, ids, &[]).await
    }

    /// `omitted` are candidates the selection left out. Delivery names them
    /// but shows none of their text, so they come without their sources. They
    /// share the first statement: a delivery asks the same number of statements
    /// with no and with 200 of them (EX-295).
    pub(super) async fn with_omitted(
        a: &mut Access,
        ids: &[&str],
        omitted: &[&str],
    ) -> Result<Self> {
        let sql = format!(
            "SELECT v.*,CASE WHEN v.id=ANY($4::text[]) THEN coalesce((SELECT jsonb_agg(s.payload ORDER BY s.id)
             FROM memory_item_sources s WHERE s.tenant_id=$1 AND s.item_id=v.id
             AND s.payload IS NOT NULL),'[]'::jsonb) END AS sources
             FROM ({VISIBLE} AND v.id=ANY($4::text[]||$5::text[])) v"
        );
        let mut rows = HashMap::new();
        // Bound each transport batch without truncating the selection.
        let mut pages: Vec<&[&str]> = ids.chunks(64).collect();
        if pages.is_empty() && !omitted.is_empty() {
            pages.push(&[]);
        }
        for (index, page) in pages.into_iter().enumerate() {
            for row in sqlx::query(&sql)
                .bind(a.scope.tenant_id)
                .bind(a.scope.binding_id)
                .bind(&a.scope.sensitivities)
                .bind(page)
                .bind(if index == 0 { omitted } else { &[] })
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
