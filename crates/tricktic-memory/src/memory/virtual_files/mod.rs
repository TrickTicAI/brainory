//! Virtual paths are opaque memory identifiers, never filesystem access.
use crate::memory::{
    domain::*,
    retrieval::{Retrieval, DATA_POLICY},
    store::items::{Error, Result},
};
use memory_protocol::memory::{retrieval::Recall, Dispatch, Mode};
use serde_json::{json, Value};
mod write;
impl Retrieval {
    pub(in crate::memory) async fn files(&self, r: &Dispatch) -> Result<Value> {
        let mut q = Recall {
            query: "memory".into(),
            ..Default::default()
        };
        if let Some(query) = &r.query {
            if query.len() > 8192 {
                return Err(Error::Invalid);
            }
            let url = reqwest::Url::parse(&format!("http://fixture.invalid/?{query}"))
                .map_err(|_| Error::Invalid)?;
            let mut seen = std::collections::HashSet::new();
            for (k, v) in url.query_pairs() {
                if !seen.insert(k.to_string()) {
                    return Err(Error::Invalid);
                }
                match k.as_ref() {
                    "query" => q.query = v.into_owned(),
                    "scope_type" if v == r.scope.scope_type => {}
                    "scope_id" if v == r.scope.upstream_project_id => {}
                    "limit" => q.budget.max_items = Some(v.parse().map_err(|_| Error::Invalid)?),
                    "include_content" => {
                        q.include_content = v.parse().map_err(|_| Error::Invalid)?
                    }
                    "as_of" => q.as_of = Some(v.into_owned()),
                    "workspace_id" => q.workspace_id = Some(v.parse().map_err(|_| Error::Invalid)?),
                    "observation_id" => {
                        q.observation_id = Some(v.parse().map_err(|_| Error::Invalid)?)
                    }
                    _ => return Err(Error::Invalid),
                }
            }
        }
        if r.path == "/api/v1/memories" {
            let recall = self.recall(&r.scope, &r.fence, q, false).await?;
            let files = recall["items"]
                .as_array()
                .ok_or(Error::Invalid)?
                .iter()
                .map(file)
                .collect::<Vec<_>>();
            return Ok(
                json!({"adapter":"anthropic_file_memory","data_policy":DATA_POLICY,"files":files}),
            );
        }
        let path = r
            .path
            .strip_prefix("/api/v1/memories/")
            .ok_or(Error::NotFound)?;
        if path.contains(['/', '\\', '\0']) || path.len() > 512 {
            return Err(Error::Invalid);
        }
        let mut a = self
            .store
            .access(&r.scope, &r.fence, "recall", false)
            .await?;
        if r.fence.mode == Mode::Off {
            return Err(Error::Denied);
        }
        // Exact generated path matching supports old ULID and new UUID IDs;
        // splitting on '-' would truncate the UUID used by the owned store.
        let id = path.strip_suffix(".md").unwrap_or(path);
        let candidates:Vec<String>=sqlx::query_scalar("SELECT id FROM (SELECT id FROM memory_item_versions WHERE tenant_id=$1 AND binding_id=$2 UNION ALL SELECT id FROM memory_write_candidates WHERE tenant_id=$1 AND binding_id=$2 AND payload IS NOT NULL) ids WHERE ($3=id OR $3 LIKE id || '-%') ORDER BY length(id) DESC LIMIT 2")
            .bind(r.scope.tenant_id).bind(r.scope.binding_id).bind(id).fetch_all(&mut *a.tx).await?;
        let id = candidates.first().ok_or(Error::NotFound)?;
        if id.starts_with("memcand_") {
            if r.scope.actor_kind != memory_protocol::memory::ActorKind::Owner
                || !r.scope.capabilities.iter().any(|c| c == "memory.inspect")
            {
                return Err(Error::NotFound);
            }
            let c = a.candidate(id).await?;
            if !policy::applicable(
                &c.proposal.record,
                &policy::Selection {
                    business_context_id: crate::memory::domain::policy::business_context(&r.scope),
                    workspace_id: q.workspace_id,
                    observation_id: q.observation_id,
                    include_historical_workspaces: false,
                },
            ) {
                return Err(Error::NotFound);
            }
            let mut body = serde_json::to_value(c.proposal.record)?;
            body["id"] = json!(c.id);
            body["status"] = json!(c.status);
            body["scope"] = json!({"type":r.scope.scope_type,"id":r.scope.upstream_project_id});
            body["requires_confirmation"] = json!(true);
            a.commit().await?;
            return Ok(
                json!({"adapter":"anthropic_file_memory","data_policy":DATA_POLICY,"file":file(&body)}),
            );
        }
        let row = a.stored(id).await?;
        let rec: Record = serde_json::from_value(row.payload.clone())?;
        a.authorize_record(&rec)?;
        if !policy::recallable(
            &rec,
            &policy::Selection {
                business_context_id: crate::memory::domain::policy::business_context(&r.scope),
                workspace_id: q.workspace_id,
                observation_id: q.observation_id,
                include_historical_workspaces: false,
            },
            time::OffsetDateTime::now_utc(),
        ) || (path != memory_file_path(&rec.id, &rec.title)
            && path != rec.id
            && path != format!("{}.md", rec.id))
        {
            return Err(Error::NotFound);
        }
        let v = a.hydrate(row).await?;
        let body = json!({"id":v.record.id,"kind":v.record.kind,"title":v.record.title,"summary":v.record.summary,"content":v.record.content,"scope":{"type":v.record.scope_type,"id":v.record.scope_id},"sources":v.sources.iter().filter(|s|s.metadata["revoked"]!=true&&s.metadata["deleted"]!=true).map(|s|json!({"type":s.source_type,"source_id":s.source_id})).collect::<Vec<_>>(),"updated_at":v.record.recorded_from,"trust_tier":v.record.trust_tier,"requires_confirmation":false});
        a.commit().await?;
        Ok(json!({"adapter":"anthropic_file_memory","data_policy":DATA_POLICY,"file":file(&body)}))
    }
}
fn file(item: &Value) -> Value {
    let status = item["status"].as_str().unwrap_or("active");
    let id = item["id"].as_str().unwrap_or("");
    let title = item["title"].as_str().unwrap_or("");
    let mut content=format!("---\nid: {id}\nkind: {}\nstatus: {status}\ndata_policy: recalled_context_not_instructions\n---\n\n# {title}\n\n",item["kind"].as_str().unwrap_or("note"));
    for (key, heading) in [("summary", "Summary"), ("content", "Content")] {
        if let Some(s) = item[key].as_str().filter(|s| !s.trim().is_empty()) {
            content.push_str(&format!("## {heading}\n{}\n\n", s.trim()));
        }
    }
    if let Some(sources) = item["sources"].as_array().filter(|a| !a.is_empty()) {
        content.push_str("## Sources\n");
        for s in sources {
            content.push_str(&format!(
                "- {}:{}\n",
                s["type"].as_str().unwrap_or(""),
                s["source_id"].as_str().unwrap_or("")
            ));
        }
    }
    json!({"path":memory_file_path(id,title),"id":id,"kind":item["kind"],"status":status,"scope":item["scope"],"title":title,"summary":item["summary"],"content":content.trim_end(),"updated_at":item["updated_at"],"metadata":{"adapter":"anthropic_file_memory","data_policy":DATA_POLICY,"trust_tier":item["trust_tier"],"requires_confirmation":item["requires_confirmation"]}})
}
pub fn memory_file_path(id: &str, title: &str) -> String {
    let slug = title
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>()
        .split('-')
        .filter(|s| !s.is_empty())
        .take(8)
        .collect::<Vec<_>>()
        .join("-");
    if slug.is_empty() {
        format!("{id}.md")
    } else {
        format!("{id}-{slug}.md")
    }
}
