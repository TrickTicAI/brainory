use super::*;
use memory_protocol::memory::{Dispatch, DispatchReply, ADAPTER_VERSION};
impl Rerank {
    pub async fn dispatch(&self, r: Dispatch) -> DispatchReply {
        let (status, body, receipt_id) = match self.dispatch_inner(&r).await {
            Ok((body, receipt)) => (200, body, receipt),
            Err(e) => {
                let (status, code) = match e {
                    Error::Invalid | Error::Response => (400, "invalid_request"),
                    Error::Denied => (403, "policy_denied"),
                    Error::NotFound => (404, "not_found"),
                    Error::Conflict => (409, "revision_conflict"),
                    Error::Quota | Error::Busy => (429, "rate_limited"),
                    _ => (503, "unavailable"),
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
            retry_after_seconds: None,
            download: None,
        }
    }
    async fn dispatch_inner(&self, r: &Dispatch) -> Result<(Value, Option<Uuid>)> {
        if r.contract_version != ADAPTER_VERSION
            || r.query.is_some()
            || r.stream_cursor.is_some()
            || serde_json::to_vec(&r.body)?.len() > 2 * 1024 * 1024
        {
            return Err(Error::Invalid);
        }
        let path = r
            .path
            .strip_prefix("/api/memory/v1/rerank")
            .ok_or(Error::NotFound)?;
        let write = r.method != "GET";
        if !write && !empty(&r.body) {
            return Err(Error::Invalid);
        }
        let mut a = self.management(&r.scope, &r.fence, write).await?;
        let mut receipt = None;
        let mut saved = None;
        let mut revision = 0;
        if write {
            let key = r
                .idempotency_key
                .as_deref()
                .filter(|s| !s.is_empty() && s.len() <= 128)
                .ok_or(Error::Invalid)?;
            let key = mac(
                a.secret,
                &json!({"purpose":"rerank-request-key.v1","key":key}),
            )?;
            revision = r
                .expected_revision
                .as_deref()
                .and_then(|s| s.parse().ok())
                .filter(|s: &i64| *s >= 0)
                .ok_or(Error::Invalid)?;
            let digest = mac(
                a.secret,
                &json!({"method":r.method,"path":r.path,"body":r.body,"revision":revision,"scope":r.scope,"fence":r.fence}),
            )?;
            let previous:Option<(Option<String>,Option<Value>,Uuid)>=sqlx::query_as("SELECT request_mac,response,receipt_id FROM memory_rerank_mutations WHERE binding_id=$1 AND actor_id=$2 AND request_key=$3")
                .bind(a.scope.binding_id).bind(a.scope.actor_id).bind(&key).fetch_optional(&mut *a.tx).await?;
            if let Some((old, response, id)) = previous {
                if old.as_deref() != Some(&digest) {
                    return Err(Error::Conflict);
                }
                let response = response.ok_or(Error::Conflict)?;
                a.commit().await?;
                return Ok((response, Some(id)));
            }
            receipt = Some(Uuid::new_v4());
            saved = Some((key, digest));
        }
        let body = match (r.method.as_str(), path) {
            ("GET", "/status") => self.status(&mut a).await?,
            ("POST", "/training-exports") if revision == 0 => {
                self.export_training(&mut a, serde_json::from_value(r.body.clone())?)
                    .await?
            }
            ("POST", "/artifacts") if revision == 0 => {
                self.register_artifact(&mut a, serde_json::from_value(r.body.clone())?)
                    .await?
            }
            ("POST", "/evaluations") if revision == 0 => {
                self.evaluate(&mut a, serde_json::from_value(r.body.clone())?)
                    .await?
            }
            ("POST", "/calibrations") if revision == 0 => {
                self.calibrate(&mut a, serde_json::from_value(r.body.clone())?)
                    .await?
            }
            ("POST", "/promote") => {
                self.promote(
                    &mut a,
                    revision,
                    serde_json::from_value(r.body.clone())?,
                    false,
                )
                .await?
            }
            ("POST", "/rollback") => {
                self.promote(
                    &mut a,
                    revision,
                    serde_json::from_value(r.body.clone())?,
                    true,
                )
                .await?
            }
            ("POST", "/incumbent") if empty(&r.body) => {
                let changed=sqlx::query("UPDATE memory_rerank_serving SET previous_artifact_id=artifact_id,artifact_id=NULL,evaluation_id=NULL,revision=revision+1 WHERE binding_id=$1 AND revision=$2")
                    .bind(a.scope.binding_id).bind(revision).execute(&mut *a.tx).await?;
                if changed.rows_affected() != 1 {
                    return Err(Error::Conflict);
                }
                json!({"revision":revision+1,"active":"incumbent","message":"The learned serving pointer is disabled. The explicitly configured incumbent or local fusion handles recall."})
            }
            ("GET", p) if p.starts_with("/training-exports/") => {
                if !a.scope.capabilities.iter().any(|c| c == "memory.export") {
                    return Err(Error::Denied);
                }
                self.training(
                    &mut a,
                    p.trim_start_matches("/training-exports/")
                        .parse()
                        .map_err(|_| Error::NotFound)?,
                )
                .await?
            }
            ("POST", p)
                if p.starts_with("/artifacts/") && p.ends_with("/retire") && empty(&r.body) =>
            {
                self.retire(
                    &mut a,
                    p.trim_start_matches("/artifacts/")
                        .trim_end_matches("/retire")
                        .parse()
                        .map_err(|_| Error::NotFound)?,
                    revision,
                )
                .await?
            }
            _ => return Err(Error::NotFound),
        };
        if let Some((key, digest)) = saved {
            sqlx::query("INSERT INTO memory_rerank_mutations(binding_id,actor_id,request_key,request_mac,response,receipt_id) VALUES($1,$2,$3,$4,$5,$6)")
                .bind(a.scope.binding_id).bind(a.scope.actor_id).bind(key).bind(digest).bind(&body).bind(receipt).execute(&mut *a.tx).await?;
        }
        a.commit().await?;
        Ok((body, receipt))
    }
}
fn empty(v: &Value) -> bool {
    v.is_null() || v == &json!({})
}
fn mac(secret: Uuid, v: &Value) -> Result<String> {
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    let mut h = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).map_err(|_| Error::Invalid)?;
    h.update(&serde_json::to_vec(v)?);
    Ok(hex::encode(h.finalize().into_bytes()))
}
