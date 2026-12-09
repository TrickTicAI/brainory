use super::*;
use hmac::{Hmac, Mac};
use sha2::Sha256;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Confirmation {
    pub preview_id: Uuid,
    pub digest: Uuid,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Edit {
    pub expected_revision: i64,
    pub replacement: Record,
    pub applicability_confirmation: Option<Confirmation>,
}
impl Edit {
    fn without_import_receipt(mut self) -> Self {
        // These describe the unchanged source snapshot, not a new owner edit.
        // Keep them on the historical version; neither inherit nor accept them
        // as caller assertions about the replacement. All other secret scanning
        // still applies to the complete replacement.
        for key in [
            "metrix_source_sha256",
            "metrix_original_expires_at",
            "metrix_lineage_state",
            "metrix_operational",
        ] {
            self.replacement.extensions.remove(key);
        }
        self
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Preview {
    pub id: Uuid,
    pub digest: Uuid,
    pub snapshot_revision: i64,
    pub expires_at: String,
    pub impact: Value,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EditReceipt {
    pub receipt_id: Uuid,
    pub item_id: String,
    pub snapshot_revision: i64,
}

impl ItemStore {
    pub async fn preview_applicability(
        &self,
        scope: &Scope,
        fence: &Fence,
        id: &str,
        edit: &Edit,
    ) -> Result<Preview> {
        let edit = edit.clone().without_import_receipt();
        let mut a = self
            .access(scope, fence, "memory.manage_content", true)
            .await?;
        let row = a.stored(id).await?;
        let before = a.hydrate(row).await?;
        if before.record.revision != edit.expected_revision || before.recorded_until.is_some() {
            return Err(Error::Conflict);
        }
        a.authorize_record(&edit.replacement)?;
        edit.replacement.validate()?;
        validate_owner_edit(&edit.replacement)?;
        super::durable::validate(&edit.replacement, scope)?;
        a.verify_observation(&edit.replacement).await?;
        let payload = a
            .applicability_impact(id, edit.expected_revision, &before, &edit.replacement)
            .await?;
        let preview = a.preview("applicability", payload).await?;
        a.commit().await?;
        Ok(preview)
    }
    pub async fn edit(
        &self,
        scope: &Scope,
        fence: &Fence,
        id: &str,
        request_id: Uuid,
        idempotency: &str,
        edit: Edit,
    ) -> Result<EditReceipt> {
        let edit = edit.without_import_receipt();
        if idempotency.is_empty() || idempotency.len() > 128 {
            return Err(Error::Invalid);
        }
        let mut a = self
            .access(scope, fence, "memory.manage_content", true)
            .await?;
        let mut mac =
            Hmac::<Sha256>::new_from_slice(a.secret.as_bytes()).map_err(|_| Error::Invalid)?;
        mac.update(&serde_json::to_vec(&("edit", id, &edit))?);
        let digest = hex::encode(mac.finalize().into_bytes());
        let receipt:Option<(Option<String>,Uuid,Option<String>)>=sqlx::query_as("SELECT request_mac,receipt_id,result_id FROM memory_item_receipts WHERE binding_id=$1 AND actor_id=$2 AND authority_epoch=$3 AND idempotency_key=$4")
            .bind(scope.binding_id).bind(scope.actor_id).bind(scope.authority_epoch).bind(idempotency).fetch_optional(&mut *a.tx).await?;
        if let Some((saved, receipt_id, result)) = receipt {
            if saved.as_deref() != Some(&digest) {
                return Err(Error::Conflict);
            }
            let item_id = result.ok_or(Error::NotFound)?;
            let allowed:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_versions v WHERE v.tenant_id=$1 AND v.binding_id=$2 AND v.id=$3 AND v.sensitivity=ANY($4) AND v.payload IS NOT NULL AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=v.tenant_id AND f.lineage_id=v.lineage_id))")
                .bind(scope.tenant_id).bind(scope.binding_id).bind(&item_id).bind(&scope.sensitivities).fetch_one(&mut *a.tx).await?;
            if !allowed {
                return Err(Error::NotFound);
            }
            let snapshot_revision = a.snapshot;
            a.commit().await?;
            return Ok(EditReceipt {
                receipt_id,
                item_id,
                snapshot_revision,
            });
        }
        let stored = a.stored(id).await?;
        if stored.recorded_until.is_some() || stored.revision != edit.expected_revision {
            return Err(Error::Conflict);
        }
        let before = a.hydrate(stored).await?;
        a.authorize_record(&edit.replacement)?;
        a.verify_observation(&edit.replacement).await?;
        if policy::applicability_changed(&before.record, &edit.replacement) {
            let confirmation = edit
                .applicability_confirmation
                .as_ref()
                .ok_or(Error::Denied)?;
            let impact = a
                .applicability_impact(id, edit.expected_revision, &before, &edit.replacement)
                .await?;
            a.confirm("applicability", confirmation, &impact).await?;
        }
        validate_owner_edit(&edit.replacement)?;
        super::durable::validate(&edit.replacement, scope)?;
        let mut after = edit.replacement;
        after.aliases = before.record.aliases.clone();
        after.id = format!("mem_{}", Uuid::new_v4());
        after.lineage_id = before.record.lineage_id;
        after.predecessor_id = Some(before.record.id.clone());
        after.revision = before.record.revision + 1;
        let boundary = OffsetDateTime::now_utc()
            .max(timestamp(&before.record.recorded_from)? + time::Duration::microseconds(1));
        // PostgreSQL timestamps have microsecond precision. Use the same exact
        // boundary in the immutable JSON snapshot and both relational windows.
        let boundary = boundary
            .replace_nanosecond(boundary.nanosecond() / 1000 * 1000)
            .map_err(|_| Error::Invalid)?;
        after.recorded_from = formatted(boundary);
        after.created_at = after.recorded_from.clone();
        after.policy_epochs = a.fence.policy_epochs.clone();
        after.applicability_revision = before.record.applicability_revision
            + i64::from(policy::applicability_changed(&before.record, &after));
        // Only this authenticated owner-management path certifies a snapshot.
        after.trust_tier = "owner".into();
        after.source_authority = "owner".into();
        after.read_only = true;
        after.verified_at = Some(after.recorded_from.clone());
        after.review_status = "approved".into();
        // EX-95: an edit that adds instruction-like text is labeled as the
        // same text written as a new memory is; a label is never lowered here.
        if crate::memory::candidates::policy::risk(&after) {
            after.instruction_risk = "high".into();
        }
        after.created_by_actor_type = "user".into();
        after.created_by_actor_id = Some(scope.actor_id.to_string());
        policy::validate_edit(&before.record, &after)?;
        sqlx::query("UPDATE memory_item_versions SET recorded_until=$3,successor_id=$4,is_latest=false WHERE tenant_id=$1 AND id=$2 AND is_latest")
            .bind(scope.tenant_id).bind(id).bind(boundary).bind(&after.id).execute(&mut *a.tx).await?;
        let mut sources = before.sources;
        sources.push(Source {
            id: format!("memsrc_{}", Uuid::new_v4()),
            incarnation_id: Uuid::new_v4(),
            source_type: "memory_review".into(),
            source_id: after.id.clone(),
            trust_tier: "owner".into(),
            source_authority: "owner".into(),
            excerpt_ref: Some("owner_curation".into()),
            evidence_note: None,
            metadata: serde_json::json!({"reviewer":scope.actor_id,"snapshot":after}),
            created_at: after.recorded_from.clone(),
            extensions: Default::default(),
        });
        let version = Version {
            record: after,
            sources,
            recorded_until: None,
            successor_id: None,
        };
        a.insert(&version).await?;
        a.advance().await?;
        let receipt_id = Uuid::new_v4();
        sqlx::query("INSERT INTO memory_item_receipts(binding_id,actor_id,authority_epoch,idempotency_key,request_id,receipt_id,request_mac,lineage_id,result_id,operation) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,'owner_edit')")
            .bind(scope.binding_id).bind(scope.actor_id).bind(scope.authority_epoch).bind(idempotency).bind(request_id).bind(receipt_id).bind(digest).bind(version.record.lineage_id).bind(&version.record.id).execute(&mut *a.tx).await?;
        let snapshot_revision = a.snapshot;
        a.commit().await?;
        Ok(EditReceipt {
            receipt_id,
            item_id: version.record.id,
            snapshot_revision,
        })
    }
}
impl Access {
    async fn applicability_impact(
        &mut self,
        id: &str,
        expected: i64,
        before: &Version,
        after: &Record,
    ) -> Result<Value> {
        let conflicts:Vec<Stored>=sqlx::query_as(&format!("{VISIBLE} AND v.is_latest AND v.status='active' AND v.entity_id=$4 AND v.attribute_key=$5 AND v.applicability_key=$6 AND v.lineage_id<>$7 ORDER BY v.id LIMIT 201"))
            .bind(self.scope.tenant_id).bind(self.scope.binding_id).bind(&self.scope.sensitivities).bind(&after.entity_id).bind(&after.attribute_key).bind(key(after,self.scope.binding_id)).bind(before.record.lineage_id).fetch_all(&mut *self.tx).await?;
        if conflicts.len() > 200 {
            return Err(Error::Incomplete);
        }
        Ok(
            serde_json::json!({"id":id,"expected_revision":expected,"source_applicability":before.record.applicability,"target_applicability":after.applicability,"replacement":after,"sources":before.sources.iter().map(|s|s.id.clone()).collect::<Vec<_>>(),"conflicts":conflicts.iter().map(|r|serde_json::json!({"id":r.id,"revision":r.revision})).collect::<Vec<_>>(),"retrieval_effect":"replace_current_applicability"}),
        )
    }
    pub(in crate::memory) async fn verify_observation(&mut self, r: &Record) -> Result<()> {
        if let Applicability::BusinessContext { scope } = &r.applicability {
            self.business_source(scope).await?;
        }
        if let Applicability::Workspace { observation } = &r.applicability {
            let exists:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_versions v WHERE v.binding_id=$1 AND v.payload->'applicability'->'observation'=$2 AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=v.tenant_id AND f.lineage_id=v.lineage_id))")
                .bind(self.scope.binding_id).bind(serde_json::to_value(observation)?).fetch_one(&mut *self.tx).await?;
            if !exists {
                return Err(Error::Unavailable);
            }
        }
        Ok(())
    }
    pub(in crate::memory) async fn preview(
        &mut self,
        kind: &str,
        payload: Value,
    ) -> Result<Preview> {
        // Expired selectors are content, not permanent audit records.
        sqlx::query(
            "DELETE FROM memory_item_previews WHERE binding_id=$1 AND expires_at<clock_timestamp()",
        )
        .bind(self.scope.binding_id)
        .execute(&mut *self.tx)
        .await?;
        let id = Uuid::new_v4();
        let digest = Uuid::new_v4();
        let expires:OffsetDateTime=sqlx::query_scalar("INSERT INTO memory_item_previews(id,binding_id,actor_id,kind,snapshot_revision,fence,digest,payload) VALUES($1,$2,$3,$4,$5,$6,$7,$8) RETURNING expires_at")
            .bind(id).bind(self.scope.binding_id).bind(self.scope.actor_id).bind(kind).bind(self.snapshot).bind(serde_json::to_value(&self.fence)?).bind(digest).bind(&payload).fetch_one(&mut *self.tx).await?;
        Ok(Preview {
            id,
            digest,
            snapshot_revision: self.snapshot,
            expires_at: formatted(expires),
            impact: payload,
        })
    }
    pub(in crate::memory) async fn confirm(
        &mut self,
        kind: &str,
        c: &Confirmation,
        payload: &Value,
    ) -> Result<()> {
        let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_previews WHERE id=$1 AND binding_id=$2 AND actor_id=$3 AND kind=$4 AND digest=$5 AND snapshot_revision=$6 AND fence=$7 AND payload=$8 AND expires_at>clock_timestamp())")
            .bind(c.preview_id).bind(self.scope.binding_id).bind(self.scope.actor_id).bind(kind).bind(c.digest).bind(self.snapshot).bind(serde_json::to_value(&self.fence)?).bind(payload).fetch_one(&mut *self.tx).await?;
        if !valid {
            return Err(Error::Conflict);
        }
        Ok(())
    }
    pub(in crate::memory) async fn insert(&mut self, v: &Version) -> Result<()> {
        self.insert_version(v, true).await
    }
    pub(super) async fn insert_history(&mut self, v: &Version) -> Result<()> {
        self.insert_version(v, false).await
    }
    async fn insert_version(&mut self, v: &Version, enqueue_entities: bool) -> Result<()> {
        let r = &v.record;
        r.validate()?;
        self.authorize_record(r)?;
        if let Applicability::BusinessContext { scope } = &r.applicability {
            self.business_source(scope).await?;
            if !v
                .sources
                .iter()
                .any(|s| s.incarnation_id == scope.source_incarnation_id)
            {
                return Err(Error::Invalid);
            }
        }
        if v.sources.len() > 200 {
            return Err(Error::Invalid);
        }
        let source_ids: Vec<Uuid> = v.sources.iter().map(|s| s.incarnation_id).collect();
        let mut lineage_ids = r.lineage_parents.clone();
        lineage_ids.push(r.lineage_id);
        let denied:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE tenant_id=$1 AND (lineage_id=ANY($2) OR source_incarnation=ANY($3)))")
            .bind(self.scope.tenant_id).bind(&lineage_ids).bind(&source_ids).fetch_one(&mut *self.tx).await?;
        if denied {
            return Err(Error::NotFound);
        }
        sqlx::query("INSERT INTO memory_item_versions(tenant_id,binding_id,id,lineage_id,revision,predecessor_id,successor_id,recorded_from,recorded_until,created_at,is_latest,status,sensitivity,entity_id,attribute_key,applicability_key,payload) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17)")
            .bind(self.scope.tenant_id).bind(self.scope.binding_id).bind(&r.id).bind(r.lineage_id).bind(r.revision).bind(&r.predecessor_id).bind(&v.successor_id).bind(timestamp(&r.recorded_from)?).bind(v.recorded_until.as_deref().map(timestamp).transpose()?).bind(timestamp(&r.created_at)?).bind(v.recorded_until.is_none()).bind(&r.status).bind(&r.sensitivity).bind(&r.entity_id).bind(&r.attribute_key).bind(key(r,self.scope.binding_id)).bind(serde_json::to_value(r)?).execute(&mut *self.tx).await?;
        for parent in &r.lineage_parents {
            sqlx::query("INSERT INTO memory_item_derivations(tenant_id,child,parent) VALUES($1,$2,$3) ON CONFLICT DO NOTHING").bind(self.scope.tenant_id).bind(r.lineage_id).bind(parent).execute(&mut *self.tx).await?;
        }
        for s in &v.sources {
            if s.id.is_empty() || s.id.len() > 256 || serde_json::to_vec(s)?.len() > 256 * 1024 {
                return Err(Error::Invalid);
            }
            sqlx::query("INSERT INTO memory_item_sources(tenant_id,item_id,id,incarnation_id,payload) VALUES($1,$2,$3,$4,$5)")
                .bind(self.scope.tenant_id).bind(&r.id).bind(&s.id).bind(s.incarnation_id).bind(serde_json::to_value(s)?).execute(&mut *self.tx).await?;
        }
        // Capture the existing admission atomically with the immutable version.
        // Dispatch still requires an assigned model, egress and current fences.
        if enqueue_entities
            && r.status == "active"
            && v.recorded_until.is_none()
            && self.learning().is_ok()
        {
            if let Some(source) = v.sources.first() {
                let (workspace_id, observation_id) = match &r.applicability {
                    Applicability::Workspace { observation } => {
                        (Some(observation.workspace_id), Some(observation.id))
                    }
                    _ => (None, None),
                };
                let reference = memory_protocol::memory::jobs::Reference {
                    scope: self.scope.clone(),
                    fence: self.fence.clone(),
                    egress_revision: 0,
                    workspace_id,
                    observation_id,
                    purpose: memory_protocol::memory::jobs::Purpose::Learning,
                    sources: vec![memory_protocol::memory::jobs::SourceRef {
                        family: "items".into(),
                        id: r.id.clone(),
                        revision: r.revision,
                        lineage: r.lineage_id,
                        incarnation: source.incarnation_id,
                    }],
                };
                sqlx::query("INSERT INTO memory_learning_queue(id,binding_id,kind,subject,reference,expires_at) VALUES($1,$2,'memory.entities',$3,$4,clock_timestamp()+interval '7 days') ON CONFLICT DO NOTHING")
                    .bind(Uuid::new_v4()).bind(self.scope.binding_id).bind(&r.id)
                    .bind(serde_json::to_value(reference)?).execute(&mut *self.tx).await?;
            }
        }
        Ok(())
    }
}
