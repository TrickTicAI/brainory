//! Scoped adapter dispatch, deliberately not installed as production authority.
use super::*;
use memory_protocol::memory::{Dispatch, DispatchReply, ADAPTER_VERSION};
impl ItemStore {
    pub async fn dispatch_writes(&self, mut r: Dispatch) -> Result<DispatchReply> {
        if r.contract_version != ADAPTER_VERSION || r.stream_cursor.is_some() {
            return Err(Error::Invalid);
        }
        if let Some(query) = r.query.take().filter(|s| !s.is_empty()) {
            if r.method != "GET" || !r.body.is_null() || query.len() > 8192 {
                return Err(Error::Invalid);
            }
            r.body = json!({});
            let mut seen = std::collections::HashSet::new();
            let url = reqwest::Url::parse(&format!("http://fixture.invalid/?{query}"))
                .map_err(|_| Error::Invalid)?;
            for (k, v) in url.query_pairs() {
                if !seen.insert(k.to_string()) {
                    return Err(Error::Invalid);
                }
                match k.as_ref() {
                    "limit" | "snapshot_revision" => {
                        r.body[&*k] = json!(v.parse::<i64>().map_err(|_| Error::Invalid)?)
                    }
                    "cursor" | "status" => r.body[&*k] = json!(v),
                    _ => return Err(Error::Unavailable),
                }
            }
        }
        if r.expected_revision.as_deref().is_some_and(|e| {
            r.body["expected_revision"]
                .as_i64()
                .is_some_and(|v| e.trim_matches('"') != v.to_string())
        }) {
            return Err(Error::Conflict);
        }
        let path = r
            .path
            .strip_prefix("/api/v1/memory/")
            .ok_or(Error::Unavailable)?;
        let parts: Vec<_> = path.split('/').collect();
        let key = r.idempotency_key.as_deref().unwrap_or("");
        let mut body = match (r.method.as_str(), parts.as_slice()) {
            ("POST", ["mcp"]) => self.dispatch_write_tool(&r).await?,
            ("POST", ["candidates"]) => {
                self.http_create(&r.scope, &r.fence, key, r.body.clone())
                    .await?
            }
            ("GET", ["candidates"]) => {
                let page = self
                    .candidates(
                        &r.scope,
                        &r.fence,
                        r.body["snapshot_revision"].as_i64(),
                        r.body["cursor"].as_str(),
                        r.body["status"].as_str(),
                        r.body["limit"].as_i64().unwrap_or(50),
                    )
                    .await?;
                let items = page
                    .items
                    .iter()
                    .map(|c| super::view::candidate_wire(c, &r.scope))
                    .collect::<Result<Vec<_>>>()?;
                json!({"items":items,"next_cursor":page.next_cursor,"snapshot_revision":page.snapshot_revision})
            }
            ("POST", ["candidates", "judge-backlog"]) => {
                self.judge_backlog(
                    &r.scope,
                    &r.fence,
                    r.body["dry_run"].as_bool().unwrap_or(true),
                    r.body["limit"].as_i64().unwrap_or(10),
                )
                .await?
            }
            ("GET", ["candidates", id]) => self.candidate_view(&r.scope, &r.fence, id).await?,
            ("POST", ["candidates", id, "scope-preview"]) => serde_json::to_value(
                self.preview_candidate_applicability(
                    &r.scope,
                    &r.fence,
                    id,
                    serde_json::from_value(r.body["applicability"].clone())?,
                )
                .await?,
            )?,
            ("POST", ["candidates", id, action])
                if ["promote", "reject", "defer", "merge"].contains(action) =>
            {
                let mut body = r.body.clone();
                body["action"] = json!(action);
                self.review_candidate(&r.scope, &r.fence, id, key, serde_json::from_value(body)?)
                    .await?
            }
            ("GET", ["review-requests"]) => {
                self.list_promotions(
                    &r.scope,
                    &r.fence,
                    r.body["snapshot_revision"].as_i64(),
                    r.body["cursor"]
                        .as_str()
                        .map(str::parse)
                        .transpose()
                        .map_err(|_| Error::Invalid)?,
                    r.body["limit"].as_i64().unwrap_or(50),
                )
                .await?
            }
            ("POST", ["review-requests"]) => {
                self.request_promotion(
                    &r.scope,
                    &r.fence,
                    key,
                    serde_json::from_value(r.body["candidate_ids"].clone())?,
                    r.body["expires_in_seconds"].as_i64().unwrap_or(900),
                )
                .await?
            }
            ("GET", ["review-requests", id]) => serde_json::to_value(
                self.promotion_status(&r.scope, &r.fence, id.parse().map_err(|_| Error::Invalid)?)
                    .await?,
            )?,
            ("POST", ["review-requests", id, "execute"]) => {
                self.execute_promotion(
                    &r.scope,
                    &r.fence,
                    id.parse().map_err(|_| Error::Invalid)?,
                    key,
                )
                .await?
            }
            ("POST", ["review-requests", id, action]) => {
                self.decide_promotion(
                    &r.scope,
                    &r.fence,
                    id.parse().map_err(|_| Error::Invalid)?,
                    key,
                    r.body["expected_revision"].as_i64().ok_or(Error::Invalid)?,
                    r.body["digest"].as_str().ok_or(Error::Invalid)?,
                    action,
                )
                .await?
            }
            _ => return Err(Error::Unavailable),
        };
        if body["candidate"].get("proposal").is_some() {
            let c: Candidate = serde_json::from_value(body["candidate"].clone())?;
            body["sources"] = serde_json::to_value(&c.proposal.sources)?;
            body["reviews"] = json!([]);
            // A write-time promotion names the memory it created.
            body["memory_item_id"] = json!(c.result_id);
            body["candidate"] = super::view::candidate_wire(&c, &r.scope)?;
        }
        let cap = r.scope.capabilities.first().ok_or(Error::Denied)?;
        self.access(&r.scope, &r.fence, cap, false)
            .await?
            .commit()
            .await?;
        Ok(DispatchReply {
            contract_version: ADAPTER_VERSION.into(),
            request_id: r.request_id,
            scope: r.scope,
            fence: r.fence,
            status: 200,
            receipt_id: body["receipt_id"].as_str().and_then(|s| s.parse().ok()),
            body,
            retry_after_seconds: None,
            download: None,
        })
    }
}
