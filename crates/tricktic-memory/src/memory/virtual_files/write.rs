use super::*;
impl Retrieval {
    pub(in crate::memory) async fn write_file(&self, r: &Dispatch) -> Result<Value> {
        // File writes are capture, unlike separately authorized owner curation.
        self.store
            .access(&r.scope, &r.fence, "memory.manage_content", true)
            .await?
            .learning()?;
        let path = r
            .path
            .strip_prefix("/api/v1/memories/")
            .map(str::to_string)
            .or_else(|| r.body["path"].as_str().map(str::to_string))
            .unwrap_or_else(|| "memories/unspecified.md".into());
        if path.len() > 500 || path.contains('\0') {
            return Err(Error::Invalid);
        }
        let mut body = r.body.clone();
        if !body.is_object() {
            return Err(Error::Invalid);
        }
        body.as_object_mut().ok_or(Error::Invalid)?.remove("path");
        if body.get("scope").is_none() {
            body["scope"] = json!({"type":r.scope.scope_type,"id":r.scope.upstream_project_id});
        }
        if body.get("kind").is_none() {
            body["kind"] = json!("note");
        }
        if body["sources"].as_array().is_none_or(|s| s.is_empty()) {
            body["sources"] = json!([{"type":"anthropic_memory_file","id":path,"evidence_note":"Written through the /memories file-memory adapter.","metadata":{"adapter":"anthropic_file_memory"}}]);
        }
        let mut translated = r.clone();
        translated.method = "POST".into();
        translated.path = "/api/v1/memory/candidates".into();
        translated.body = body;
        let reply = self.store.dispatch_writes(translated).await?;
        let mut candidate = reply.body["candidate"].clone();
        candidate["sources"] = reply.body["sources"].clone();
        candidate["requires_confirmation"] = json!(true);
        Ok(
            json!({"adapter":"anthropic_file_memory","data_policy":DATA_POLICY,"file":file(&candidate),"candidate_id":candidate["id"],"review_required":true,"receipt_id":reply.receipt_id}),
        )
    }
}
