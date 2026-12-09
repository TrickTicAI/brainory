use super::*;
use memory_protocol::memory::{Dispatch, DispatchReply, ADAPTER_VERSION};
impl References {
    pub async fn current_revision(&self, s: &Scope, f: &Fence) -> Result<i64> {
        let a = self.store.access(s, f, "memory.export", false).await?;
        let revision = a.snapshot;
        a.commit().await?;
        Ok(revision)
    }
    pub async fn status(&self, s: &Scope, f: &Fence) -> Result<Value> {
        let mut a = self.store.access(s, f, "memory.inspect", false).await?;
        if f.mode == Mode::Off {
            return Err(Error::Denied);
        }
        let row=sqlx::query("SELECT s.*,coalesce(s.observed_at>clock_timestamp()-interval '120 seconds',false) AS recent FROM memory_reference_sources s WHERE binding_id=$1 AND tenant_id=$2 AND repository_id=$3 AND sensitivity=ANY($4) AND NOT excluded AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=s.tenant_id AND (f.lineage_id=s.lineage OR f.source_incarnation=s.incarnation))")
            .bind(s.binding_id).bind(s.tenant_id).bind(s.repository_id).bind(&s.sensitivities).fetch_optional(&mut *a.tx).await?;
        let value = if let Some(row) = row {
            let snapshot=sqlx::query("SELECT * FROM memory_reference_snapshots WHERE source_id=$1 AND published AND sections IS NOT NULL")
                .bind(row.try_get::<Uuid,_>("id")?).fetch_optional(&mut *a.tx).await?;
            let observed: Option<Value> = row.try_get("observed")?;
            let available: bool = row.try_get("observed_available")?;
            let recent: bool = row.try_get("recent")?;
            let revision: i64 = row.try_get("revision")?;
            let (indexed, sections, coverage, id, time, state) = if let Some(p) = snapshot {
                let commits: Value = p.try_get("commits")?;
                let section: Value = p.try_get("sections")?;
                let fresh = recent
                    && p.try_get::<i64, _>("source_revision")? == revision
                    && observed.as_ref() == Some(&commits);
                let partial = section
                    .as_array()
                    .is_none_or(|v| v.iter().any(|s| s["status"] != "complete"));
                (
                    Some(commits),
                    section,
                    p.try_get::<Value, _>("coverage")?,
                    Some(p.try_get::<Uuid, _>("id")?),
                    Some(
                        p.try_get::<time::OffsetDateTime, _>("indexed_at")?
                            .format(&time::format_description::well_known::Rfc3339)
                            .map_err(|_| Error::Invalid)?,
                    ),
                    if !available {
                        "unavailable"
                    } else if !fresh {
                        "stale"
                    } else if partial {
                        "partial"
                    } else {
                        "fresh"
                    },
                )
            } else {
                (None, json!([]), json!([]), None, None, "unavailable")
            };
            json!({"schema":SCHEMA,"identity":row.try_get::<Value,_>("identity")?,"source_revision":revision,"snapshot_id":id,"snapshot_revision":a.snapshot,"indexed_commits":indexed,"observed_commits":observed,"indexed_at":time,"freshness":state,"sections":sections,"coverage":coverage,"workspace_applicability":"unverified","refresh_available":f.mode==Mode::Learn && !f.paused && !s.read_only && s.capabilities.iter().any(|c|c=="memory.manage_content")})
        } else {
            json!({"schema":SCHEMA,"freshness":"unavailable","workspace_applicability":"unverified","sections":[],"coverage":["repository_adapter_unavailable"],"refresh_available":false})
        };
        a.commit().await?;
        Ok(value)
    }
    pub async fn entries(
        &self,
        s: &Scope,
        f: &Fence,
        snapshot: Uuid,
        revision: i64,
        after: Option<&str>,
    ) -> Result<Value> {
        if after.is_some_and(|c| c.len() > 256 || c.bytes().any(|b| b.is_ascii_control())) {
            return Err(Error::Invalid);
        }
        let mut a = self.store.access(s, f, "memory.inspect", false).await?;
        if f.mode == Mode::Off {
            return Err(Error::Denied);
        }
        if a.snapshot != revision {
            return Err(Error::Expired);
        }
        let visible: bool = sqlx::query_scalar(&format!(
            "SELECT EXISTS(SELECT 1 {} AND p.id=$5 AND p.published)",
            family::VISIBLE
        ))
        .bind(s.binding_id)
        .bind(s.tenant_id)
        .bind(s.repository_id)
        .bind(&s.sensitivities)
        .bind(snapshot)
        .fetch_one(&mut *a.tx)
        .await?;
        if !visible {
            return Err(Error::NotFound);
        }
        let rows=sqlx::query("SELECT key,payload FROM memory_reference_entries WHERE snapshot_id=$1 AND kind='row' AND ($2::text IS NULL OR key>$2) ORDER BY key LIMIT 51")
            .bind(snapshot).bind(after).fetch_all(&mut *a.tx).await?;
        let more = rows.len() > 50;
        let mut cursor = None;
        let mut entries = vec![];
        for row in rows.into_iter().take(50) {
            cursor = Some(row.try_get::<String, _>("key")?);
            entries.push(row.try_get::<Value, _>("payload")?);
        }
        a.commit().await?;
        Ok(
            json!({"entries":entries,"next_cursor":if more{cursor}else{None},"snapshot_id":snapshot,"snapshot_revision":revision}),
        )
    }
    pub async fn dispatch(&self, r: Dispatch) -> Result<DispatchReply> {
        self.dispatch_with_worker(r, None).await
    }
    /// Authenticated adapter composition binds a registered worker and repository.
    pub async fn dispatch_with_worker(
        &self,
        r: Dispatch,
        worker: Option<(&jobs::Worker, &dyn crate::memory::ports::Repository)>,
    ) -> Result<DispatchReply> {
        if r.contract_version != ADAPTER_VERSION || r.stream_cursor.is_some() {
            return Err(Error::Invalid);
        }
        if r.query.as_ref().is_some_and(|q| q.len() > 2048) {
            return Err(Error::Invalid);
        }
        let path = r
            .path
            .strip_prefix("/api/memory/v1")
            .or_else(|| r.path.strip_prefix("/api/v1/memory"))
            .unwrap_or(&r.path);
        let body = match (r.method.as_str(), path) {
            ("GET", "/references/status") if r.query.is_none() => {
                let mut status = self.status(&r.scope, &r.fence).await?;
                if worker.is_none() {
                    status["refresh_available"] = json!(false);
                }
                status
            }
            ("GET", "/references/entries") => {
                let url = reqwest::Url::parse(&format!(
                    "http://fixture.invalid/?{}",
                    r.query.as_deref().unwrap_or("")
                ))
                .map_err(|_| Error::Invalid)?;
                let mut snapshot = None;
                let mut revision = None;
                let mut cursor = None;
                let mut seen = std::collections::BTreeSet::new();
                for (k, v) in url.query_pairs() {
                    if !seen.insert(k.clone()) {
                        return Err(Error::Invalid);
                    }
                    match k.as_ref() {
                        "snapshot_id" => snapshot = Some(v.parse().map_err(|_| Error::Invalid)?),
                        "snapshot_revision" => {
                            revision = Some(v.parse().map_err(|_| Error::Invalid)?)
                        }
                        "cursor" => cursor = Some(v.into_owned()),
                        _ => return Err(Error::Invalid),
                    }
                }
                self.entries(
                    &r.scope,
                    &r.fence,
                    snapshot.ok_or(Error::Invalid)?,
                    revision.ok_or(Error::Invalid)?,
                    cursor.as_deref(),
                )
                .await?
            }
            ("POST", "/references/refresh") if r.query.is_none() => {
                let (w, p) = worker.ok_or(Error::Unavailable)?;
                if r.body != json!({}) && !r.body.is_null() {
                    return Err(Error::Invalid);
                }
                let revision = r
                    .expected_revision
                    .as_deref()
                    .and_then(|v| v.trim_matches('"').parse().ok())
                    .ok_or(Error::Conflict)?;
                let key = r
                    .idempotency_key
                    .as_deref()
                    .and_then(|k| k.parse().ok())
                    .ok_or(Error::Invalid)?;
                if let Some(receipt) = self
                    .prior_refresh(&r.scope, &r.fence, key, revision, w)
                    .await?
                {
                    receipt
                } else {
                    self.observe(&r.scope, &r.fence, p).await?;
                    self.refresh(&r.scope, &r.fence, key, revision, w).await?
                }
            }
            _ => return Err(Error::Unavailable),
        };
        let receipt_id = body["receipt_id"].as_str().and_then(|s| s.parse().ok());
        Ok(DispatchReply {
            contract_version: ADAPTER_VERSION.into(),
            request_id: r.request_id,
            scope: r.scope,
            fence: r.fence,
            status: if receipt_id.is_some() { 202 } else { 200 },
            body,
            receipt_id,
            retry_after_seconds: None,
            download: None,
        })
    }
}
