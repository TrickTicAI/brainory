use super::*;
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewDefinition {
    pub title: String,
    pub content: String,
    #[serde(default)]
    pub summary: String,
    pub definition: Value,
    pub applicability: Applicability,
    #[serde(default = "normal")]
    pub sensitivity: String,
}
fn normal() -> String {
    "normal".into()
}
impl Operational {
    pub async fn create(
        &self,
        s: &Scope,
        f: &Fence,
        key: &str,
        kind: &str,
        input: NewDefinition,
    ) -> Result<Value> {
        let mut a = self
            .store
            .access(s, f, "memory.manage_content", true)
            .await?;
        if a.fence.paused || a.effective_mode() == memory_protocol::memory::Mode::Off {
            return Err(Error::Denied);
        }
        let args = json!({"kind":"note","title":input.title,"content":input.content,"summary":input.summary,"sensitivity":input.sensitivity,"confidence":"confirmed","scope":{"type":s.scope_type,"id":s.upstream_project_id},"metadata":{"operational":input.definition}});
        let mac=a.request_mac(&json!({"operation":"operational_create","kind":kind,"input":args,"applicability":input.applicability}))?;
        if let Some(v) = a.replay_effect(key, &mac).await? {
            a.commit().await?;
            return Ok(v);
        }
        let mut record =
            crate::memory::candidates::tools::tool_record(s, f, &args, input.applicability)?;
        record.kind = kind.into();
        record.trust_tier = "owner".into();
        record.source_authority = "owner".into();
        record.created_by_actor_type = "user".into();
        record.read_only = true;
        record.review_status = "approved".into();
        record.verified_at = Some(record.recorded_from.clone());
        a.authorize_record(&record)?;
        a.verify_observation(&record).await?;
        match kind {
            "pointer" => {
                let p: Pointer = serde_json::from_value(input.definition)?;
                p.validate()?;
                p.host(&mut a).await?;
                p.applicability(&record)?;
            }
            "procedural" => {
                let p: Procedure = serde_json::from_value(input.definition)?;
                p.validate()?;
                p.references(&mut a).await?;
            }
            _ => return Err(Error::Invalid),
        }
        record.validate()?;
        domain::validate_owner_edit(&record)?;
        let id = record.id.clone();
        let source = domain::Source {
            id: format!("memsrc_{}", Uuid::new_v4()),
            incarnation_id: Uuid::new_v4(),
            source_type: "memory_review".into(),
            source_id: s.actor_id.to_string(),
            trust_tier: "owner".into(),
            source_authority: "owner".into(),
            excerpt_ref: None,
            evidence_note: Some("Owner-created operational definition".into()),
            metadata: json!({"revision":1}),
            created_at: record.recorded_from.clone(),
            extensions: Default::default(),
        };
        a.insert(&Version {
            record,
            sources: vec![source],
            recorded_until: None,
            successor_id: None,
        })
        .await?;
        a.advance().await?;
        let result=a.save_effect(key,&mac,vec![id.clone()],json!({"item_id":id,"revision":1,"validation":if kind=="pointer"{"required"}else{"reference_checked"}})).await?;
        a.commit().await?;
        Ok(result)
    }
}
