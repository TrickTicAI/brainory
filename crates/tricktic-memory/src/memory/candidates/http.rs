//! Owner HTTP input normalization. Actor/source authority still comes from the
//! authenticated operation, never legacy proposed_by fields.
use super::*;
impl ItemStore {
    pub(super) async fn http_create(
        &self,
        scope: &Scope,
        fence: &Fence,
        key: &str,
        body: Value,
    ) -> Result<Value> {
        self.access(scope, fence, "memory.manage_content", true)
            .await?
            .commit()
            .await?;
        if body.get("record").is_some() {
            return self
                .create_candidate(scope, fence, key, serde_json::from_value(body)?)
                .await;
        }
        // A relayed agent proposal lowers authority; it never raises it.
        let agent = match (&body["authored_by"], &body["auto_promote"]) {
            (Value::Null, Value::Null) => None,
            (Value::String(by), Value::Null | Value::Bool(_)) if by == "agent" => {
                Some(super::AgentProposal {
                    auto_promote: body["auto_promote"].as_bool().unwrap_or(false),
                    host: None,
                })
            }
            _ => return Err(Error::Invalid),
        };
        if body["sources"]
            .as_array()
            .is_none_or(|s| s.is_empty() || s.len() > 200)
        {
            return Err(Error::Invalid);
        }
        let input = json!({"operation":"http_candidate","body":body});
        let applicability = if let Some(value) = body.get("applicability") {
            serde_json::from_value(value.clone())?
        } else if let Some(repository_id) = scope.repository_id {
            Applicability::Project { repository_id }
        } else if scope.scope_type == "global_user" {
            Applicability::OwnerPreference
        } else {
            return Err(Error::Invalid);
        };
        let mut args = body.clone();
        if args.get("kind").is_none() {
            args["kind"] = json!("semantic");
        }
        let record = super::tools::tool_record(scope, fence, &args, applicability)?;
        let sources = body["sources"]
            .as_array()
            .ok_or(Error::Invalid)?
            .iter()
            .map(|s| {
                Ok(Source {
                    id: format!("memsrc_{}", Uuid::new_v4()),
                    incarnation_id: s["incarnation_id"]
                        .as_str()
                        .map(str::parse)
                        .transpose()
                        .map_err(|_| Error::Invalid)?
                        .unwrap_or_else(Uuid::new_v4),
                    source_type: s["type"].as_str().ok_or(Error::Invalid)?.into(),
                    source_id: s["id"]
                        .as_str()
                        .or_else(|| s["source_id"].as_str())
                        .ok_or(Error::Invalid)?
                        .into(),
                    trust_tier: "owner".into(),
                    source_authority: "owner".into(),
                    excerpt_ref: s["excerpt_ref"].as_str().map(str::to_string),
                    evidence_note: s["evidence_note"].as_str().map(str::to_string),
                    metadata: s.get("metadata").cloned().unwrap_or(json!({})),
                    created_at: record.created_at.clone(),
                    extensions: Default::default(),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        self.create_candidate_input(
            scope,
            fence,
            key,
            Proposal {
                record,
                sources,
                target: None,
                admission_id: None,
                forget: false,
            },
            Some(input),
            agent,
        )
        .await
    }
}
