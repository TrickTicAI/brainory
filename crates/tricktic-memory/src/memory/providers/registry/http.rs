//! Adapter envelope for isolated owned-authority qualification. Production
//! facade routing remains with its configured single authority.
use super::super::credentials::Material;
use super::*;
use memory_protocol::memory::{Dispatch, DispatchReply, ADAPTER_VERSION};
impl Providers {
    pub async fn dispatch(&self, r: Dispatch) -> DispatchReply {
        let result = self.dispatch_inner(&r).await;
        let (status, body, receipt_id) = match result {
            Ok((body, receipt)) => (200, body, receipt),
            Err(e) => {
                let (status, code) = match e {
                    Error::NotFound => (404, "not_found"),
                    Error::Denied => (403, "policy_denied"),
                    Error::Conflict => (409, "revision_conflict"),
                    Error::Invalid => (400, "invalid_request"),
                    Error::Quota | Error::Busy => (429, "rate_limited"),
                    Error::Cancelled => (409, "policy_changed"),
                    Error::Unknown => (503, "outcome_unknown"),
                    Error::Untestable => (409, "credential_untestable"),
                    Error::TestRequired => (409, "test_required"),
                    Error::JudgeIsWriter => (409, "judge_is_writer"),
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
            retry_after_seconds: if status == 429 { Some(60) } else { None },
            download: None,
        }
    }
    async fn dispatch_inner(&self, r: &Dispatch) -> Result<(Value, Option<Uuid>)> {
        if r.contract_version != ADAPTER_VERSION
            || r.stream_cursor.is_some()
            || serde_json::to_vec(&r.body)?.len() > 16384
        {
            return Err(Error::Invalid);
        }
        let mutation = r.method != "GET";
        // Provider lists first: no request asks a provider in its transaction.
        self.fetch_lists(r).await;
        let mut a = self.management(&r.scope, &r.fence, mutation).await?;
        let mut receipt = None;
        let mut key = None;
        let mut fingerprint = None;
        let mut revision = 0;
        if mutation {
            let k = r
                .idempotency_key
                .as_ref()
                .filter(|s| !s.is_empty() && s.len() <= 128)
                .ok_or(Error::Invalid)?;
            revision = r
                .expected_revision
                .as_deref()
                .and_then(|s| s.parse::<i64>().ok())
                .filter(|n| *n >= 0)
                .ok_or(Error::Invalid)?;
            let digest = budget::mac(
                a.secret,
                &json!({"method":r.method,"path":r.path,"revision":revision,"body":r.body}),
            )?;
            let old=sqlx::query("SELECT request_mac,receipt_id,response FROM memory_provider_mutations WHERE binding_id=$1 AND actor_id=$2 AND request_key=$3").bind(a.scope.binding_id).bind(a.scope.actor_id).bind(k).fetch_optional(&mut *a.tx).await?;
            if let Some(row) = old {
                if row.try_get::<String, _>("request_mac")? != digest {
                    return Err(Error::Conflict);
                }
                let response = row.try_get("response")?;
                let id = row.try_get("receipt_id")?;
                a.commit().await?;
                return Ok((response, Some(id)));
            }
            key = Some(k);
            fingerprint = Some(digest);
            let stable = budget::mac(
                a.secret,
                &json!({"purpose":"provider-mutation-receipt-v1","actor":a.scope.actor_id,"binding":a.scope.binding_id,"key":k}),
            )?;
            receipt = Some(stable[..32].parse().map_err(|_| Error::Invalid)?);
        }
        let body = self
            .operation(&mut a, r, revision, receipt.unwrap_or(r.request_id))
            .await?;
        if let Some(k) = key {
            sqlx::query("INSERT INTO memory_provider_mutations(binding_id,actor_id,request_key,request_mac,receipt_id,response) VALUES($1,$2,$3,$4,$5,$6)")
                .bind(a.scope.binding_id).bind(a.scope.actor_id).bind(k).bind(fingerprint).bind(receipt).bind(&body).execute(&mut *a.tx).await?;
        }
        a.commit().await?;
        Ok((body, receipt))
    }
    async fn operation(
        &self,
        a: &mut Access,
        r: &Dispatch,
        revision: i64,
        effect: Uuid,
    ) -> Result<Value> {
        // EX-31: the account-level settings API has its own router.
        if let Some(path) = r
            .path
            .strip_prefix(memory_protocol::memory::settings::PREFIX)
        {
            return self.account_settings(a, r, path, revision, effect).await;
        }
        let after = r
            .query
            .as_deref()
            .map(|q| {
                q.strip_prefix("after=")
                    .filter(|s| {
                        !s.is_empty()
                            && s.len() <= 40
                            && s.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
                    })
                    .ok_or(Error::Invalid)
            })
            .transpose()?;
        if after.is_some()
            && (r.method != "GET"
                || !matches!(
                    r.path.as_str(),
                    "/api/v1/settings/model-assignments/history"
                        | "/api/v1/settings/memory-usage"
                        | "/api/memory/v1/settings/memory-usage"
                        | "/api/v1/secrets"
                ))
        {
            return Err(Error::Invalid);
        }
        let after_uuid = if r.path.ends_with("/history") {
            None
        } else {
            after
                .map(str::parse::<Uuid>)
                .transpose()
                .map_err(|_| Error::Invalid)?
        };
        let path = r
            .path
            .strip_prefix("/api/v1")
            .or_else(|| r.path.strip_prefix("/api/memory/v1"))
            .ok_or(Error::NotFound)?;
        match (r.method.as_str(), path) {
            ("GET", "/settings/model-surfaces") => self.surfaces(a).await,
            ("GET", "/settings/model-defaults") => self.model_defaults(a).await,
            ("POST", p) if p.starts_with("/settings/model-defaults/") => {
                if !(r.body.is_null() || r.body == json!({})) {
                    return Err(Error::Invalid);
                }
                let key = p.trim_start_matches("/settings/model-defaults/");
                let s = Surface::ALL
                    .into_iter()
                    .find(|s| s.key() == key)
                    .ok_or(Error::NotFound)?;
                let promoted = self.promote_default(a, s, revision).await?;
                settings::record_default(a, s, &promoted).await?;
                Ok(promoted)
            }
            ("GET", "/settings/model-catalogs") => self.catalogs(a).await,
            ("POST", "/settings/model-catalogs/refresh")
                if r.body.is_null() || r.body == json!({}) =>
            {
                self.refresh_catalogs(a).await
            }
            ("GET", "/settings/model-assignments/history") => {
                let rows:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('id',id,'surface',surface,'revision',revision,'assignment',active,'changed_at',changed_at) FROM memory_provider_history WHERE binding_id=$1 AND ($2::bigint IS NULL OR id<$2) ORDER BY id DESC LIMIT 101").bind(a.scope.binding_id).bind(after.map(str::parse::<i64>).transpose().map_err(|_|Error::Invalid)?).fetch_all(&mut *a.tx).await?;
                Ok(page(rows))
            }
            ("GET", "/settings/memory-jev") => {
                let settings = super::super::jev::Selector::settings(a).await?;
                let counters = super::super::jev::Selector::counters_with(a).await?;
                Ok(
                    json!({"revision":settings.revision,"configuration":settings.config,"counters":counters,
                    "identity":memory_protocol::memory::providers::jev::Identity::new(settings.revision)}),
                )
            }
            ("PUT", "/settings/memory-jev") => {
                let configuration = serde_json::from_value(r.body.clone())?;
                let revision =
                    super::super::jev::Selector::configure_with(a, revision, configuration).await?;
                Ok(json!({"revision":revision}))
            }
            ("GET", "/settings/memory-budget") => {
                let rows:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('scope',CASE WHEN scope_id=tenant_id THEN 'tenant' ELSE 'project' END,'revision',revision,'policy',policy) FROM memory_provider_policies WHERE tenant_id=$1 AND scope_id=ANY($2)").bind(a.scope.tenant_id).bind(vec![a.scope.tenant_id,a.scope.binding_id]).fetch_all(&mut *a.tx).await?;
                Ok(
                    json!({"policies":rows,"message":"Both tenant and project policy must permit a call. Missing policy blocks egress."}),
                )
            }
            ("PUT", "/settings/memory-budget") => {
                #[derive(serde::Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Edit {
                    scope: String,
                    policy: Policy,
                }
                let edit: Edit = serde_json::from_value(r.body.clone())?;
                if !matches!(edit.scope.as_str(), "tenant" | "project") {
                    return Err(Error::Invalid);
                }
                self.save_policy(a, edit.scope == "tenant", revision, edit.policy)
                    .await
            }
            ("GET", "/settings/memory-usage") => {
                let rows:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('id',id,'surface',surface,'generation_mode',generation_mode,'job_id',job_id,'external_retention',external_retention,'assignment_revision',assignment_revision,'state',state,'purpose',purpose,'attempts',attempts,'reserved_microusd',reserved_microusd,'cost',cost,'observed_model',observed_model,'observed_revision',observed_revision,'created_at',created_at) FROM memory_provider_usage WHERE tenant_id=$1 AND binding_id=$2 AND ($3::uuid IS NULL OR id<$3) ORDER BY id DESC LIMIT 101").bind(a.scope.tenant_id).bind(a.scope.binding_id).bind(after_uuid).fetch_all(&mut *a.tx).await?;
                Ok(page(rows))
            }
            ("GET", "/settings/model-credentials") => self.account_credentials(a).await,
            (method, "/settings/codex-login" | "/settings/codex-models") => {
                self.codex_operation(a, method, &path["/settings/".len()..], &r.body)
                    .await
            }
            ("POST", "/settings/model-credential-adoption")
                if r.body.is_null() || r.body == json!({}) =>
            {
                if revision != 0 {
                    return Err(Error::Conflict);
                }
                self.adopt_account_credentials(a).await
            }
            (method, p) if p.starts_with("/settings/model-credentials/") => {
                let provider = p.trim_start_matches("/settings/model-credentials/");
                match method {
                    "PUT" => {
                        #[derive(serde::Deserialize)]
                        #[serde(deny_unknown_fields)]
                        struct Replace {
                            material: String,
                        }
                        let body: Replace = serde_json::from_value(r.body.clone())?;
                        let material = Material(body.material.into_bytes());
                        self.replace_account_credential(a, provider, revision, material, effect)
                            .await
                    }
                    "DELETE" => self.revoke_account_credential(a, provider, revision).await,
                    _ => Err(Error::NotFound),
                }
            }
            ("GET", "/secrets") => {
                let rows:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('id',id,'surface',surface,'revision',revision,'revoked',revoked) FROM memory_provider_credentials WHERE tenant_id=$1 AND binding_id=$2 AND ($3::uuid IS NULL OR id<$3) ORDER BY id DESC LIMIT 101").bind(a.scope.tenant_id).bind(a.scope.binding_id).bind(after_uuid).fetch_all(&mut *a.tx).await?;
                Ok(page(rows))
            }
            ("DELETE", p) if p.starts_with("/secrets/") => {
                let id: Uuid = p
                    .trim_start_matches("/secrets/")
                    .parse()
                    .map_err(|_| Error::NotFound)?;
                let updated=sqlx::query("UPDATE memory_provider_credentials SET sealed=NULL,revoked=true,revision=revision+1 WHERE id=$1 AND tenant_id=$2 AND binding_id=$3 AND revision=$4 AND NOT revoked").bind(id).bind(a.scope.tenant_id).bind(a.scope.binding_id).bind(revision).execute(&mut *a.tx).await?;
                if updated.rows_affected() != 1 {
                    return Err(Error::NotFound);
                }
                Ok(json!({"id":id,"revoked":true,"revision":revision+1}))
            }
            (method, p) if p.starts_with("/settings/model-surfaces/") => {
                let parts = p
                    .trim_start_matches("/settings/model-surfaces/")
                    .split('/')
                    .collect::<Vec<_>>();
                let s = Surface::ALL
                    .into_iter()
                    .find(|s| s.key() == parts[0])
                    .ok_or(Error::NotFound)?;
                if parts.len() != 2 {
                    return Err(Error::NotFound);
                }
                match (method, parts[1]) {
                    ("PATCH", "assignment") => {
                        #[derive(serde::Deserialize)]
                        #[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
                        enum Edit {
                            Draft { assignment: Assignment },
                            Apply,
                        }
                        match serde_json::from_value::<Edit>(r.body.clone())? {
                            Edit::Draft { assignment } => {
                                self.save_draft(a, s, revision, assignment).await
                            }
                            Edit::Apply => self.apply(a, s, revision).await,
                        }
                    }
                    ("POST", "test") if r.body.is_null() || r.body == json!({}) => {
                        self.test(a, s, revision, effect).await
                    }
                    _ => Err(Error::NotFound),
                }
            }
            _ => Err(Error::NotFound),
        }
    }
}
fn page(mut rows: Vec<Value>) -> Value {
    let more = rows.len() > 100;
    rows.truncate(100);
    let next = if more {
        rows.last().map(|v| v["id"].clone())
    } else {
        None
    };
    json!({"items":rows,"partial":more,"limit":100,"next_cursor":next})
}
