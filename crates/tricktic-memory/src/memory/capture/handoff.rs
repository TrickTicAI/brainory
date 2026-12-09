use super::*;
use hmac::{Hmac, Mac};
use sha2::Sha256;
impl Capture {
    /// Persist evidence and its receipt atomically. Both hook and daemon teardown
    /// use this same source/span/phase key; neither is a second memory writer.
    pub async fn handoff(&self, scope: &Scope, fence: &Fence, h: Handoff) -> Result<Receipt> {
        let key = format!("{}:{}", h.admission_id, h.phase);
        self.handoff_with_key(scope, fence, h, &key).await
    }
    pub async fn handoff_with_key(
        &self,
        scope: &Scope,
        fence: &Fence,
        h: Handoff,
        key: &str,
    ) -> Result<Receipt> {
        if key.is_empty()
            || key.len() > 128
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
        {
            return Err(Error::Invalid);
        }
        if !scope.sensitivities.iter().any(|v| v == "normal") {
            return Err(Error::Denied);
        }
        if h.version != VERSION
            || h.start < 0
            || h.end < h.start
            || !["checkpoint", "compact", "final"].contains(&h.phase.as_str())
            || h.summary.is_empty()
            || h.summary.len() > SUMMARY_BYTES
            || h.files_touched.len() > 40
            || h.commands_run.len() > 40
            || serde_json::to_vec(&h)?.len() > 128 * 1024
        {
            return Err(Error::Invalid);
        }
        // All strings, including nested usage/effort keys, are screened again at
        // the authority. Hook redaction is defense in depth, never authorization.
        screen(&serde_json::to_value(&h)?, 0)?;
        let mut a = self.store.access(scope, fence, "remember", true).await?;
        a.learning()?;
        // EX-65: a span that touched a never-capture path is not captured.
        if crate::memory::service::path_excluded(&mut a.tx, scope, &h.files_touched).await? {
            return Err(Error::Denied);
        }
        let credential = a.credential().await?;
        let row=sqlx::query("SELECT s.*,a.observation AS admitted_observation,a.expires_at FROM memory_capture_sources s JOIN memory_capture_admissions a ON a.source_id=s.id WHERE s.id=$1 AND s.binding_id=$2 AND s.actor_id=$3 AND a.id=$4 AND a.generation=$5 AND a.start_offset=$6 AND a.end_offset=$7 AND a.fence=$8 AND a.scope=$9 AND a.credential_id=$10 AND s.client_version=1 AND NOT a.revoked AND a.expires_at>clock_timestamp() AND NOT s.erased AND NOT s.excluded AND NOT s.internal FOR SHARE OF s,a")
            .bind(h.source_id).bind(scope.binding_id).bind(scope.actor_id).bind(h.admission_id).bind(h.generation).bind(h.start).bind(h.end).bind(serde_json::to_value(fence)?).bind(serde_json::to_value(scope)?).bind(credential).fetch_optional(&mut *a.tx).await?.ok_or(Error::Denied)?;
        a.constrain_deadline(row.try_get("expires_at")?);
        let incarnation: Uuid = row.try_get("incarnation")?;
        let admitted_app = applicability(row.try_get("admitted_observation")?)?;
        if let crate::memory::domain::Applicability::BusinessContext { scope: source } =
            &admitted_app
        {
            a.business_source(source).await?;
        }
        let lineage: Uuid = row.try_get("lineage")?;
        let erased:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE tenant_id=$1 AND (lineage_id=$2 OR source_incarnation=$3))")
            .bind(scope.tenant_id).bind(lineage).bind(incarnation).fetch_one(&mut *a.tx).await?;
        if erased {
            return Err(Error::Denied);
        }
        let mut mac =
            Hmac::<Sha256>::new_from_slice(a.secret.as_bytes()).map_err(|_| Error::Invalid)?;
        mac.update(&serde_json::to_vec(&h)?);
        let digest = hex::encode(mac.finalize().into_bytes());
        let saved:Option<Option<String>>=sqlx::query_scalar("SELECT request_mac FROM memory_capture_requests WHERE binding_id=$1 AND actor_id=$2 AND authority_epoch=$3 AND request_key=$4")
            .bind(scope.binding_id).bind(scope.actor_id).bind(scope.authority_epoch).bind(key).fetch_optional(&mut *a.tx).await?;
        if saved
            .as_ref()
            .is_some_and(|v| v.as_deref() != Some(&digest))
        {
            return Err(Error::Conflict);
        }
        let previous:Option<(Uuid,Option<String>)>=sqlx::query_as("SELECT id,request_mac FROM memory_capture_handoffs WHERE source_id=$1 AND generation=$2 AND start_offset=$3 AND end_offset=$4 AND phase=$5")
            .bind(h.source_id).bind(h.generation).bind(h.start).bind(h.end).bind(&h.phase).fetch_optional(&mut *a.tx).await?;
        let (id, replayed) = if let Some((id, saved)) = previous {
            if saved.as_deref() != Some(&digest) {
                return Err(Error::Conflict);
            }
            (id, true)
        } else {
            let id = Uuid::new_v4();
            // Coding v1 retains its existing label. Business provenance is
            // typed without changing the wire shape of legacy handoffs.
            let payload_applicability = match &admitted_app {
                crate::memory::domain::Applicability::Workspace { .. } => json!("workspace"),
                _ => serde_json::to_value(&admitted_app)?,
            };
            let payload = json!({"handoff":h,"agent":row.try_get::<String,_>("agent")?,"session_id":row.try_get::<Option<Uuid>,_>("session_id")?,"run_id":row.try_get::<Option<Uuid>,_>("run_id")?,"source_incarnation":incarnation,"lineage":lineage,"applicability":payload_applicability,"trust_tier":"derived_untrusted","review_status":"pending","consolidation_requested":h.phase!="checkpoint"});
            sqlx::query("INSERT INTO memory_capture_handoffs(id,source_id,admission_id,generation,start_offset,end_offset,phase,request_mac,payload,observation) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)")
                .bind(id).bind(h.source_id).bind(h.admission_id).bind(h.generation).bind(h.start).bind(h.end).bind(&h.phase).bind(&digest).bind(payload).bind(row.try_get::<Value,_>("admitted_observation")?).execute(&mut *a.tx).await?;
            crate::memory::feedback::signals::handoff(&mut a, id, row.try_get("session_id")?)
                .await?;
            crate::memory::quality::causal_ab::effort(&mut a, row.try_get("session_id")?, &h)
                .await?;
            if let crate::memory::domain::Applicability::Workspace { observation } = &admitted_app {
                if h.phase != "checkpoint" {
                    queue_extraction(
                        &mut a,
                        id,
                        observation,
                        lineage,
                        incarnation,
                        row.try_get("binding_wide")?,
                    )
                    .await?;
                }
            }
            a.advance().await?;
            (id, false)
        };
        if saved.is_none() {
            sqlx::query("INSERT INTO memory_capture_requests(binding_id,actor_id,authority_epoch,request_key,receipt_id,request_mac) VALUES($1,$2,$3,$4,$5,$6)").bind(scope.binding_id).bind(scope.actor_id).bind(scope.authority_epoch).bind(key).bind(id).bind(&digest).execute(&mut *a.tx).await?;
        }
        a.commit().await?;
        Ok(Receipt {
            id,
            source_id: h.source_id,
            start: h.start,
            end: h.end,
            phase: h.phase,
            replayed,
        })
    }
}
fn screen(v: &Value, depth: u8) -> Result<()> {
    if depth > 12 {
        return Err(Error::Invalid);
    }
    match v {
        Value::String(s) => {
            if crate::memory::domain::raw_secret_signal(s).is_some() {
                return Err(Error::Invalid);
            }
        }
        Value::Array(a) => {
            for v in a {
                screen(v, depth + 1)?;
            }
        }
        Value::Object(m) => {
            for (k, v) in m {
                if crate::memory::domain::raw_secret_signal(k).is_some() {
                    return Err(Error::Invalid);
                };
                screen(v, depth + 1)?;
            }
        }
        _ => {}
    }
    Ok(())
}

impl Capture {
    /// Teardown after an already delivered Stop uses its exact admitted bytes;
    /// it never reopens the transcript or manufactures another source identity.
    pub async fn finalize(&self, scope: &Scope, fence: &Fence, source: Uuid) -> Result<Receipt> {
        self.finalize_with_key(scope, fence, source, None).await
    }
    pub async fn finalize_with_key(
        &self,
        scope: &Scope,
        fence: &Fence,
        source: Uuid,
        key: Option<&str>,
    ) -> Result<Receipt> {
        let mut a = self.store.access(scope, fence, "remember", true).await?;
        a.learning()?;
        let value:Value=sqlx::query_scalar("SELECT h.payload->'handoff' FROM memory_capture_handoffs h JOIN memory_capture_sources s ON s.id=h.source_id WHERE s.id=$1 AND s.binding_id=$2 AND s.actor_id=$3 AND h.payload IS NOT NULL AND NOT s.erased AND NOT s.internal AND NOT s.excluded ORDER BY h.created_at DESC,h.id DESC LIMIT 1")
            .bind(source).bind(scope.binding_id).bind(scope.actor_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?;
        a.commit().await?;
        let mut h: Handoff = serde_json::from_value(value)?;
        h.phase = "final".into();
        if let Some(key) = key {
            self.handoff_with_key(scope, fence, h, key).await
        } else {
            self.handoff(scope, fence, h).await
        }
    }
}

/// EX-08: a finished session waits for extraction and judging, whichever
/// client captured it. The worker submits it under this admitted Scope and
/// Fence once the binding's extraction model is configured.
async fn queue_extraction(
    a: &mut crate::memory::store::items::Access,
    handoff: Uuid,
    observation: &crate::memory::domain::Observation,
    lineage: Uuid,
    incarnation: Uuid,
    binding_wide: bool,
) -> Result<()> {
    use memory_protocol::memory::jobs::{Purpose, Reference, SourceRef};
    let reference = Reference {
        scope: a.scope.clone(),
        fence: a.fence.clone(),
        egress_revision: 0,
        workspace_id: Some(observation.workspace_id),
        observation_id: Some(observation.id),
        purpose: Purpose::Learning,
        sources: vec![SourceRef {
            family: "capture".into(),
            id: handoff.to_string(),
            revision: 1,
            lineage,
            incarnation,
        }],
    };
    sqlx::query("INSERT INTO memory_learning_queue(id,binding_id,kind,subject,reference,payload,expires_at) VALUES($1,$2,'memory.consolidate',$3,$4,$5,clock_timestamp()+interval '7 days') ON CONFLICT DO NOTHING")
        .bind(Uuid::new_v4()).bind(a.scope.binding_id).bind(handoff.to_string()).bind(serde_json::to_value(&reference)?)
        .bind(json!({"binding_applicability":binding_wide})).execute(&mut *a.tx).await?;
    Ok(())
}
