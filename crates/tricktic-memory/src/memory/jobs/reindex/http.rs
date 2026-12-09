//! Owned-authority adapter routes. Preview and activation are separate effects.
use super::*;
use memory_protocol::memory::{Dispatch, DispatchReply, ADAPTER_VERSION};
impl Reindex {
    pub async fn dispatch(&self, r: Dispatch) -> DispatchReply {
        let (status, body, receipt_id) = match self.dispatch_inner(&r).await {
            Ok((body, receipt)) => (200, body, receipt),
            Err(e) => {
                let (status, code) = match e {
                    Error::Invalid => (400, "invalid_request"),
                    Error::Denied => (403, "policy_denied"),
                    Error::NotFound => (404, "not_found"),
                    Error::Conflict => (409, "revision_conflict"),
                    Error::Quota | Error::Busy => (429, "rate_limited"),
                    Error::Unknown => (503, "outcome_unknown"),
                    Error::Unavailable | Error::Contention(_) => (503, "unavailable"),
                };
                (
                    status,
                    json!({"code":code,"message":e.to_string(),"request_id":r.request_id}),
                    None,
                )
            }
        };
        DispatchReply {
            contract_version: ADAPTER_VERSION.into(),
            request_id: r.request_id,
            scope: r.scope,
            fence: r.fence,
            status,
            body,
            receipt_id,
            retry_after_seconds: if status == 429 { Some(60) } else { None },
            download: None,
        }
    }
    async fn dispatch_inner(&self, r: &Dispatch) -> Result<(Value, Option<Uuid>)> {
        if r.contract_version != ADAPTER_VERSION
            || r.query.is_some()
            || r.stream_cursor.is_some()
            || serde_json::to_vec(&r.body)?.len() > 16384
        {
            return Err(Error::Invalid);
        }
        let mutation = r.method != "GET";
        if !mutation && !empty(&r.body) {
            return Err(Error::Invalid);
        }
        let mut a = self.access(&r.scope, &r.fence, mutation).await?;
        let mut saved = None;
        let mut receipt = None;
        let mut revision = 0;
        if mutation {
            let key = r
                .idempotency_key
                .as_deref()
                .filter(|s| !s.is_empty() && s.len() <= 128)
                .ok_or(Error::Invalid)?;
            let key = mac(
                a.secret,
                &json!({"purpose":"embedding-client-key.v1","key":key}),
            )?;
            revision = r
                .expected_revision
                .as_deref()
                .and_then(|s| s.parse().ok())
                .filter(|n: &i64| *n >= 0)
                .ok_or(Error::Invalid)?;
            let digest = mac(
                a.secret,
                &json!({"method":r.method,"path":r.path,"revision":revision,"body":r.body,"scope":a.scope,"fence":a.fence}),
            )?;
            let old=sqlx::query("SELECT request_mac,receipt_id,response FROM memory_embedding_mutations WHERE binding_id=$1 AND actor_id=$2 AND request_key=$3")
                .bind(a.scope.binding_id).bind(a.scope.actor_id).bind(&key).fetch_optional(&mut *a.tx).await?;
            if let Some(old) = old {
                if old.try_get::<Option<String>, _>("request_mac")?.as_deref()
                    != Some(digest.as_str())
                {
                    return Err(Error::Conflict);
                }
                let body: Value = old
                    .try_get::<Option<Value>, _>("response")?
                    .ok_or(Error::Conflict)?;
                let receipt = old.try_get("receipt_id")?;
                a.commit().await?;
                return Ok((body, Some(receipt)));
            }
            let stable = mac(
                a.secret,
                &json!({"purpose":"embedding-mutation.v1","actor":a.scope.actor_id,"binding":a.scope.binding_id,"key":key}),
            )?;
            receipt = Some(stable[..32].parse::<Uuid>().map_err(|_| Error::Invalid)?);
            saved = Some((key, digest));
        }
        let body = self.operation(&mut a, r, revision).await?;
        if let Some((key, digest)) = saved {
            sqlx::query("INSERT INTO memory_embedding_mutations(binding_id,actor_id,request_key,request_mac,receipt_id,response) VALUES($1,$2,$3,$4,$5,$6)")
                .bind(a.scope.binding_id).bind(a.scope.actor_id).bind(key).bind(digest).bind(receipt).bind(&body).execute(&mut *a.tx).await?;
        }
        a.commit().await?;
        Ok((body, receipt))
    }
    async fn operation(&self, a: &mut Access, r: &Dispatch, revision: i64) -> Result<Value> {
        let path = r
            .path
            .strip_prefix("/api/memory/v1/embeddings")
            .or_else(|| r.path.strip_prefix("/api/v1/memory/embeddings"))
            .ok_or(Error::NotFound)?;
        match (r.method.as_str(), path) {
            ("GET", "/status") => {
                let pointer = Self::pointer(a).await?;
                let read = if let Some(id) = pointer.0 {
                    Some(Self::stored_space(a, id).await?)
                } else {
                    None
                };
                let active = self
                    .providers
                    .embedding_selection(a, None)
                    .await
                    .ok()
                    .and_then(|(revision, model)| {
                        embeddings::space::validate(&model, revision).ok().map(
                            |space| json!({"revision":revision,"assignment":model,"space":space}),
                        )
                    });
                let mut runs:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('id',id,'revision',revision,'space_id',space_id,'state',state,'reason',reason) FROM memory_embedding_reindexes WHERE binding_id=$1 AND actor_id=$2 ORDER BY created_at DESC,id DESC LIMIT 101")
                    .bind(a.scope.binding_id).bind(a.scope.actor_id).fetch_all(&mut *a.tx).await?;
                let more_runs = runs.len() > 100;
                runs.truncate(100);
                Ok(
                    json!({"read_space":read,"previous_space":pointer.1,"revision":pointer.2,"active_assignment":active,"reindexes":runs,"more_reindexes":more_runs,"provider_contracts":self.providers.embedding_contracts(),
                    "message":"Eligible current items are indexed continuously in the selected read space. Manual repair uses a scope/cost preview; model changes retain versioned backfill and read switching.",
                    "continuous_indexing":Self::continuous_health(a).await?,
                    "legacy_indexes":"Preserved; no native vector assignment is inferred from a truncated legacy index."}),
                )
            }
            ("POST", "/reindex-preview") if revision == 0 => {
                self.preview(a, serde_json::from_value(r.body.clone())?)
                    .await
            }
            ("POST", "/reindexes") if revision == 0 => {
                self.activate(a, serde_json::from_value(r.body.clone())?)
                    .await
            }
            ("POST", "/shadow-preview") if revision == 0 => {
                self.shadow_preview(a, serde_json::from_value(r.body.clone())?)
                    .await
            }
            ("POST", "/shadows") if revision == 0 => {
                self.start_shadow(a, serde_json::from_value(r.body.clone())?)
                    .await
            }
            ("POST", "/read-space") => {
                self.switch(a, revision, serde_json::from_value(r.body.clone())?, false)
                    .await
            }
            ("POST", "/rollback") => {
                self.switch(a, revision, serde_json::from_value(r.body.clone())?, true)
                    .await
            }
            (method, p) if p.starts_with("/reindexes/") => {
                let parts = p
                    .trim_start_matches("/reindexes/")
                    .split('/')
                    .collect::<Vec<_>>();
                let id = parts[0].parse().map_err(|_| Error::NotFound)?;
                match (method, parts.get(1).copied()) {
                    ("GET", None) => self.run_status(a, id).await,
                    ("POST", Some(action @ ("cancel" | "resume")))
                        if parts.len() == 2 && empty(&r.body) =>
                    {
                        self.control(a, id, revision, action == "resume").await
                    }
                    _ => Err(Error::NotFound),
                }
            }
            ("GET", p) if p.starts_with("/shadows/") => {
                self.shadow_status(
                    a,
                    p.trim_start_matches("/shadows/")
                        .parse()
                        .map_err(|_| Error::NotFound)?,
                )
                .await
            }
            _ => Err(Error::NotFound),
        }
    }
}
fn empty(body: &Value) -> bool {
    body.is_null() || body == &json!({})
}
