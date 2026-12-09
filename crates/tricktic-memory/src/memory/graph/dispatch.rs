use super::*;
use memory_protocol::memory::{Dispatch, DispatchReply, ADAPTER_VERSION};
impl Graph {
    pub async fn dispatch(&self, r: Dispatch) -> Result<DispatchReply> {
        if r.contract_version != ADAPTER_VERSION || r.stream_cursor.is_some() {
            return Err(Error::Invalid);
        }
        let q = filters(&r)?;
        q.validate()?;
        let path = r.path.replace("/api/memory/v1/", "/api/v1/memory/");
        let key = r.idempotency_key.as_deref().unwrap_or("");
        let data = if let Some(route) = path.strip_prefix("/api/v1/memory/graph/") {
            if r.method == "POST" && matches!(route, "evidence" | "relations") {
                self.curate(&r, route).await?
            } else if r.method == "GET" {
                self.page(&r.scope, &r.fence, q, route).await?
            } else {
                return Err(Error::Unavailable);
            }
        } else if path == "/api/v1/memory/graph" && r.method == "GET" {
            self.page(&r.scope, &r.fence, q, "entities").await?
        } else if let Some(path) = path.strip_prefix("/api/v1/memory/entities/") {
            let mut parts = path.split('/');
            let id = parts
                .next()
                .ok_or(Error::Invalid)?
                .parse()
                .map_err(|_| Error::Invalid)?;
            let action = parts.next();
            if parts.next().is_some() {
                return Err(Error::Invalid);
            }
            let revision = || -> Result<i64> {
                let n = r.body["expected_revision"].as_i64().ok_or(Error::Invalid)?;
                if r.expected_revision
                    .as_deref()
                    .is_none_or(|v| v.trim_matches('"') != n.to_string())
                {
                    return Err(Error::Conflict);
                }
                Ok(n)
            };
            match (r.method.as_str(), action) {
                ("PATCH", None) => {
                    self.rename(
                        &r.scope,
                        &r.fence,
                        id,
                        q,
                        key,
                        revision()?,
                        r.body["canonical_name"].as_str().ok_or(Error::Invalid)?,
                    )
                    .await?
                }
                ("POST", Some("merge-preview")) => {
                    self.merge_preview(
                        &r.scope,
                        &r.fence,
                        id,
                        uuid(&r.body, "target_entity_id")?,
                        q,
                    )
                    .await?
                }
                ("POST", Some("merge")) => {
                    self.merge(
                        &r.scope,
                        &r.fence,
                        id,
                        uuid(&r.body, "target_entity_id")?,
                        q,
                        key,
                        revision()?,
                        uuid(&r.body, "preview_id")?,
                        r.body["digest"].as_str().ok_or(Error::Invalid)?,
                    )
                    .await?
                }
                ("GET", Some("items")) => self.items(&r.scope, &r.fence, id, q).await?,
                _ => return Err(Error::Unavailable),
            }
        } else {
            return Err(Error::Unavailable);
        };
        let receipt_id = data["receipt_id"].as_str().and_then(|s| s.parse().ok());
        self.store
            .access(&r.scope, &r.fence, "memory.inspect", false)
            .await?
            .commit()
            .await?;
        Ok(DispatchReply {
            contract_version: ADAPTER_VERSION.into(),
            request_id: r.request_id,
            scope: r.scope,
            fence: r.fence,
            status: 200,
            body: data,
            retry_after_seconds: None,
            receipt_id,
            download: None,
        })
    }
}
fn uuid(v: &Value, k: &str) -> Result<Uuid> {
    v[k].as_str()
        .ok_or(Error::Invalid)?
        .parse()
        .map_err(|_| Error::Invalid)
}
fn filters(r: &Dispatch) -> Result<Query> {
    let mut q = Query::default();
    let Some(query) = &r.query else {
        return Ok(q);
    };
    if query.len() > 16000 {
        return Err(Error::Invalid);
    }
    let url = reqwest::Url::parse(&format!("http://fixture.invalid/?{query}"))
        .map_err(|_| Error::Invalid)?;
    let mut seen = BTreeSet::new();
    for (key, v) in url.query_pairs() {
        if !seen.insert(key.clone()) {
            return Err(Error::Invalid);
        }
        match key.as_ref() {
            "search" => q.search = Some(v.into_owned()),
            "kind" => q.kind = Some(v.into_owned()),
            "relation_kind" => q.relation_kind = Some(v.into_owned()),
            "cursor" => q.cursor = Some(v.into_owned()),
            "workspace_id" => q.workspace_id = Some(v.parse().map_err(|_| Error::Invalid)?),
            "observation_id" => q.observation_id = Some(v.parse().map_err(|_| Error::Invalid)?),
            "focus_entity_id" => q.focus_entity_id = Some(v.parse().map_err(|_| Error::Invalid)?),
            "entity_id" => q.entity_id = Some(v.parse().map_err(|_| Error::Invalid)?),
            "limit" => q.limit = Some(v.parse().map_err(|_| Error::Invalid)?),
            "node_limit" => q.node_limit = Some(v.parse().map_err(|_| Error::Invalid)?),
            "edge_limit" => q.edge_limit = Some(v.parse().map_err(|_| Error::Invalid)?),
            "top_member_limit" => q.top_member_limit = Some(v.parse().map_err(|_| Error::Invalid)?),
            "max_depth" => q.max_depth = Some(v.parse().map_err(|_| Error::Invalid)?),
            "scope_type" if v == r.scope.scope_type => {}
            "scope_id" if v == r.scope.upstream_project_id => {}
            _ => return Err(Error::Invalid),
        }
    }
    Ok(q)
}
