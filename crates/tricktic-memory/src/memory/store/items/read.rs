use super::*;
use crate::memory::domain::policy::{applicable, Selection};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use hmac::{Hmac, Mac};
use sha2::Sha256;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct LibraryQuery {
    pub limit: Option<i64>,
    pub status: Option<String>,
    pub as_of: Option<String>,
    pub valid_at: Option<String>,
    #[serde(default)]
    pub selection: Selection,
    /// Owner inspection may explicitly include quarantined/legacy records.
    #[serde(default)]
    pub include_quarantine: bool,
    pub cursor: Option<String>,
    /// Library search: case-insensitive text in the title, summary or content.
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub confidence: Option<String>,
    #[serde(default)]
    pub sensitivity: Option<String>,
    /// One exact tag.
    #[serde(default)]
    pub tag: Option<String>,
    /// One exact source type or source id.
    #[serde(default)]
    pub source: Option<String>,
    /// Newest first. Paging stays keyset (cursor-only) in either direction.
    #[serde(default)]
    pub descending: bool,
}
impl LibraryQuery {
    fn validate(&self) -> Result<()> {
        let short = |v: &Option<String>, max: usize| {
            v.as_ref()
                .is_none_or(|v| !v.trim().is_empty() && v.len() <= max)
        };
        if !short(&self.query, 512)
            || !short(&self.kind, 64)
            || !short(&self.tag, 256)
            || !short(&self.source, 256)
            || self
                .confidence
                .as_ref()
                .is_some_and(|c| !CONFIDENCE.contains(&c.as_str()))
            || self
                .sensitivity
                .as_ref()
                .is_some_and(|c| !SENSITIVITY.contains(&c.as_str()))
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}
#[derive(Debug, Serialize, Deserialize)]
pub struct Page {
    pub items: Vec<Version>,
    pub next_cursor: Option<String>,
    pub snapshot_revision: i64,
}
#[derive(Serialize, Deserialize)]
struct Cursor {
    history: Option<String>,
    binding: Uuid,
    actor: Uuid,
    snapshot: i64,
    query: LibraryQuery,
    created_at: String,
    id: String,
    expires: i64,
    fence: Fence,
}

impl ItemStore {
    pub async fn detail(&self, scope: &Scope, fence: &Fence, id: &str) -> Result<Version> {
        let mut a = self.access(scope, fence, "memory.inspect", false).await?;
        let row = a.stored(id).await?;
        let v = a.hydrate(row).await?;
        a.commit().await?;
        Ok(v)
    }
    pub async fn history(
        &self,
        scope: &Scope,
        fence: &Fence,
        id: &str,
        query: LibraryQuery,
    ) -> Result<Page> {
        self.page(scope, fence, query, Some(id), "memory.inspect")
            .await
    }
    pub async fn library(&self, scope: &Scope, fence: &Fence, query: LibraryQuery) -> Result<Page> {
        self.page(scope, fence, query, None, "memory.inspect").await
    }
    async fn page(
        &self,
        scope: &Scope,
        fence: &Fence,
        mut q: LibraryQuery,
        history: Option<&str>,
        capability: &str,
    ) -> Result<Page> {
        let mut a = self.access(scope, fence, capability, false).await?;
        q.selection.business_context_id = crate::memory::domain::policy::business_context(scope);
        let limit = q.limit.unwrap_or(50);
        q.validate()?;
        if !(1..=200).contains(&limit)
            || q.status
                .as_ref()
                .is_some_and(|s| !STATUS.contains(&s.as_str()))
        {
            return Err(Error::Invalid);
        }
        let as_of = q.as_of.as_deref().map(timestamp).transpose()?;
        let valid = q.valid_at.as_deref().map(timestamp).transpose()?;
        let token = q.cursor.take();
        let mut after_time: Option<OffsetDateTime> = None;
        let mut after_id = String::new();
        if let Some(token) = token {
            let (payload, mac) = token.split_once('.').ok_or(Error::Invalid)?;
            let bytes = URL_SAFE_NO_PAD
                .decode(payload)
                .map_err(|_| Error::Invalid)?;
            let mut check =
                Hmac::<Sha256>::new_from_slice(a.secret.as_bytes()).map_err(|_| Error::Invalid)?;
            check.update(&bytes);
            check
                .verify_slice(&URL_SAFE_NO_PAD.decode(mac).map_err(|_| Error::Invalid)?)
                .map_err(|_| Error::Invalid)?;
            let c: Cursor = serde_json::from_slice(&bytes)?;
            if c.history.as_deref() != history
                || c.binding != scope.binding_id
                || c.actor != scope.actor_id
                || c.query != q
                || c.fence != *fence
                || c.snapshot != a.snapshot
                || c.expires < OffsetDateTime::now_utc().unix_timestamp()
            {
                return Err(Error::Expired);
            }
            after_time = Some(timestamp(&c.created_at)?);
            after_id = c.id;
        }
        let lineage = if let Some(id) = history {
            Some(a.stored(id).await?.lineage_id)
        } else {
            None
        };
        // Bound scan as well as response. Filtered scans return continuation even
        // for an empty page; never load the entire library to filter in memory.
        // Library filters run in SQL so a filtered page is as full as the
        // limit allows; workspace applicability stays a per-record check.
        let (after, order) = if q.descending {
            ("<", "DESC")
        } else {
            (">", "ASC")
        };
        let rows:Vec<Stored>=sqlx::query_as(&format!("{VISIBLE} AND ($4::uuid IS NULL OR v.lineage_id=$4) AND ($5::timestamptz IS NULL OR (v.created_at,v.id){after}($5,$6)) AND ($7::timestamptz IS NULL OR (v.recorded_from<=$7 AND (v.recorded_until IS NULL OR v.recorded_until>$7))) AND ($4 IS NOT NULL OR $7 IS NOT NULL OR v.is_latest) AND ($9::text IS NULL OR v.status=$9) AND ($10::text IS NULL OR v.sensitivity=$10) AND ($11::text IS NULL OR v.payload->>'kind'=$11) AND ($12::text IS NULL OR v.payload->>'confidence'=$12) AND ($13::text IS NULL OR (jsonb_typeof(v.payload->'tags')='array' AND v.payload->'tags' ? $13)) AND ($14::text IS NULL OR EXISTS(SELECT 1 FROM memory_item_sources s WHERE s.tenant_id=v.tenant_id AND s.item_id=v.id AND s.payload IS NOT NULL AND $14 IN (s.payload->>'source_type',s.payload->>'source_id'))) AND ($15::text IS NULL OR strpos(lower(concat_ws(' ',v.payload->>'title',v.payload->>'summary',v.payload->>'content')),lower($15))>0) ORDER BY v.created_at {order},v.id {order} LIMIT $8"))
            .bind(scope.tenant_id).bind(scope.binding_id).bind(&scope.sensitivities).bind(lineage).bind(after_time).bind(after_id).bind(as_of).bind(limit+1)
            .bind(&q.status).bind(&q.sensitivity).bind(&q.kind).bind(&q.confidence).bind(&q.tag).bind(&q.source).bind(&q.query)
            .fetch_all(&mut *a.tx).await?;
        let has_more = rows.len() > limit as usize;
        let mut items = Vec::new();
        let mut last = None;
        for row in rows.into_iter().take(limit as usize) {
            let v = a.hydrate(row).await?;
            last = Some((v.record.created_at.clone(), v.record.id.clone()));
            if q.status.as_ref().is_some_and(|s| s != &v.record.status) {
                continue;
            }
            if history.is_none()
                && !(applicable(&v.record, &q.selection)
                    || (q.include_quarantine
                        && v.record.applicability == Applicability::Quarantine))
            {
                continue;
            }
            if let Some(t) = valid {
                if timestamp(&v.record.valid_from)? > t
                    || v.record
                        .valid_until
                        .as_deref()
                        .map(timestamp)
                        .transpose()?
                        .is_some_and(|end| end <= t)
                {
                    continue;
                }
            }
            items.push(v);
        }
        let next_cursor = if has_more {
            let (created_at, id) = last.ok_or(Error::Invalid)?;
            let bytes = serde_json::to_vec(&Cursor {
                history: history.map(str::to_owned),
                binding: scope.binding_id,
                actor: scope.actor_id,
                snapshot: a.snapshot,
                query: q,
                created_at,
                id,
                expires: OffsetDateTime::now_utc().unix_timestamp() + 600,
                fence: fence.clone(),
            })?;
            let mut mac =
                Hmac::<Sha256>::new_from_slice(a.secret.as_bytes()).map_err(|_| Error::Invalid)?;
            mac.update(&bytes);
            Some(format!(
                "{}.{}",
                URL_SAFE_NO_PAD.encode(&bytes),
                URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
            ))
        } else {
            None
        };
        let snapshot_revision = a.snapshot;
        a.commit().await?;
        Ok(Page {
            items,
            next_cursor,
            snapshot_revision,
        })
    }
}
