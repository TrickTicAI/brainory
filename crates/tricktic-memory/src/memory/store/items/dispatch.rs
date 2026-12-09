//! Same adapter envelope as the scoped facade. This is not mounted on the
//! production router. An isolated authenticated adapter can select OwnedFixture.
use super::*;
use memory_protocol::memory::{Dispatch, DispatchReply, ADAPTER_VERSION};

impl ItemStore {
    pub async fn dispatch(&self, request: Dispatch) -> Result<DispatchReply> {
        if request.contract_version != ADAPTER_VERSION || request.stream_cursor.is_some() {
            return Err(Error::Invalid);
        }
        let context_path = request
            .path
            .strip_prefix("/api/memory/v1")
            .or_else(|| request.path.strip_prefix("/api/v1/memory"))
            .unwrap_or(&request.path);
        if matches!(context_path, "/context-pack" | "/proactive-surface")
            || context_path.starts_with("/context/")
        {
            return crate::memory::context::Context::new(self.clone())
                .dispatch(request)
                .await;
        }
        if request.path.starts_with("/api/memory/v1/references/")
            || request.path.starts_with("/api/v1/memory/references/")
        {
            return crate::memory::reference::References::from_store(self.clone())
                .dispatch(request)
                .await;
        }
        if request.path.starts_with("/api/memory/v1/entities/")
            || request.path.starts_with("/api/v1/memory/graph")
            || request.path.starts_with("/api/v1/memory/entities/")
        {
            return crate::memory::graph::Graph::from_store(self.clone())
                .dispatch(request)
                .await;
        }
        let mut receipt_id = None;
        let body =
            match (request.method.as_str(), request.path.as_str()) {
                ("GET", "/api/v1/memory/items") => {
                    let q = filters(&request)?;
                    serde_json::to_value(self.library(&request.scope, &request.fence, q).await?)?
                }
                (method, path) if path.starts_with("/api/v1/memory/items/") => {
                    let suffix = path
                        .strip_prefix("/api/v1/memory/items/")
                        .ok_or(Error::Invalid)?;
                    if let Some(id) = suffix.strip_suffix("/staleness-signal") {
                        if method != "POST" || id.contains('/') || request.query.is_some() {
                            return Err(Error::Unavailable);
                        }
                        self.staleness_signal(&request.scope, &request.fence, id, &request.body)
                            .await?
                    } else if let Some(id) = suffix.strip_suffix("/history") {
                        if method != "GET" || id.contains('/') {
                            return Err(Error::Unavailable);
                        }
                        let q = filters(&request)?;
                        serde_json::to_value(
                            self.history(&request.scope, &request.fence, id, q).await?,
                        )?
                    } else if !suffix.contains('/') && method == "GET" {
                        if request.query.as_deref().is_some_and(|q| !q.is_empty()) {
                            return Err(Error::Invalid);
                        }
                        serde_json::to_value(
                            self.detail(&request.scope, &request.fence, suffix).await?,
                        )?
                    } else if !suffix.contains('/') && method == "PATCH" {
                        if request.query.as_deref().is_some_and(|q| !q.is_empty()) {
                            return Err(Error::Invalid);
                        }
                        let edit: Edit = serde_json::from_value(request.body.clone())?;
                        if request.expected_revision.as_deref().is_some_and(|r| {
                            r.trim_matches('"') != edit.expected_revision.to_string()
                        }) {
                            return Err(Error::Conflict);
                        }
                        let result = self
                            .edit(
                                &request.scope,
                                &request.fence,
                                suffix,
                                request.request_id,
                                request.idempotency_key.as_deref().ok_or(Error::Invalid)?,
                                edit,
                            )
                            .await?;
                        receipt_id = Some(result.receipt_id);
                        serde_json::to_value(result)?
                    } else {
                        return Err(Error::Unavailable);
                    }
                }
                _ => return Err(Error::Unavailable),
            };
        // Reauthorize the reply after transaction completion to prevent a
        // policy/deletion change between hydration and adapter delivery.
        let a = self
            .access(&request.scope, &request.fence, "memory.inspect", false)
            .await?;
        a.commit().await?;
        Ok(DispatchReply {
            contract_version: ADAPTER_VERSION.into(),
            request_id: request.request_id,
            scope: request.scope,
            fence: request.fence,
            status: 200,
            body,
            retry_after_seconds: None,
            receipt_id,
            download: None,
        })
    }
}

fn filters(request: &Dispatch) -> Result<LibraryQuery> {
    let Some(query) = &request.query else {
        return if request.body.is_null() {
            Ok(LibraryQuery::default())
        } else {
            Ok(serde_json::from_value(request.body.clone())?)
        };
    };
    if query.len() > 8192 || !request.body.is_null() {
        return Err(Error::Invalid);
    }
    let url = reqwest::Url::parse(&format!("http://fixture.invalid/?{query}"))
        .map_err(|_| Error::Invalid)?;
    let mut result = LibraryQuery::default();
    let mut seen = std::collections::HashSet::new();
    let text = |value: std::borrow::Cow<'_, str>| Some(value.into_owned());
    for (name, value) in url.query_pairs() {
        // `include_historical` is the ADE Library's name for the same switch.
        let canonical = match name.as_ref() {
            "include_historical" => "include_historical_workspaces",
            other => other,
        };
        if !seen.insert(canonical.to_owned()) {
            return Err(Error::Invalid);
        }
        match name.as_ref() {
            "query" => result.query = text(value),
            "kind" => result.kind = text(value),
            "confidence" => result.confidence = text(value),
            "sensitivity" => result.sensitivity = text(value),
            "tag" => result.tag = text(value),
            "source" => result.source = text(value),
            "order" => {
                result.descending = match value.as_ref() {
                    "created_desc" => true,
                    "created_asc" => false,
                    _ => return Err(Error::Invalid),
                }
            }
            // Paging is cursor-only: follow `next_cursor`. A first page may
            // say offset 0; any other offset is refused, never approximated.
            "offset" if value == "0" => {}
            "limit" => result.limit = Some(value.parse().map_err(|_| Error::Invalid)?),
            "status" => result.status = Some(value.into_owned()),
            "as_of" => result.as_of = Some(value.into_owned()),
            "valid_at" => result.valid_at = Some(value.into_owned()),
            "cursor" => result.cursor = Some(value.into_owned()),
            "workspace_id" => {
                result.selection.workspace_id = Some(value.parse().map_err(|_| Error::Invalid)?)
            }
            "observation_id" => {
                result.selection.observation_id = Some(value.parse().map_err(|_| Error::Invalid)?)
            }
            "include_historical_workspaces" | "include_historical" => {
                result.selection.include_historical_workspaces =
                    value.parse().map_err(|_| Error::Invalid)?
            }
            "include_quarantine" => {
                result.include_quarantine = value.parse().map_err(|_| Error::Invalid)?
            }
            _ => return Err(Error::Invalid),
        }
    }
    Ok(result)
}
