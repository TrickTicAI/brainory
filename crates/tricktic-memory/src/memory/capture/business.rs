//! Trusted runtime/import adapter seam. Deliberately absent from HTTP dispatch.
use super::*;
use crate::memory::domain::{Applicability, Source};
use memory_protocol::memory::business_context::*;

/// The adapter attests these identifiers from its authenticated run/import,
/// never from agent tool arguments. External unknown revisions fail closed.
pub struct AttestedBusinessSource {
    pub provenance: BusinessApplicability,
    pub lineage: Uuid,
    pub excluded: bool,
    pub internal: bool,
}
impl Capture {
    pub async fn register_business(
        &self,
        scope: &Scope,
        fence: &Fence,
        source: AttestedBusinessSource,
    ) -> Result<Uuid> {
        source.provenance.validate().map_err(|_| Error::Invalid)?;
        if !source.provenance.revision_known() {
            return Err(Error::Unavailable);
        }
        let mut a = self.store.access(scope, fence, "remember", false).await?;
        let b = a.business.as_ref().ok_or(Error::Denied)?;
        let p = &source.provenance;
        if p.owner_id != b.owner
            || p.customer_id != b.customer
            || p.context_revision != b.context_revision
            || p.grant_revision != b.grant_revision
            || p.context_id.0.to_string() != scope.upstream_project_id
        {
            return Err(Error::Denied);
        }
        if let BusinessAttestation::OwnerImport { operator_id } = p.attestation {
            if operator_id != b.operator
                || scope.actor_kind != memory_protocol::memory::ActorKind::Owner
            {
                return Err(Error::Denied);
            }
        }
        if let BusinessAttestation::Connector {
            connector_id,
            generation,
        } = p.attestation
        {
            if !b.runtime.as_ref().is_some_and(|r| {
                r.connector_id == connector_id && r.connector_generation == generation
            }) {
                return Err(Error::Denied);
            }
        }
        let erased: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE tenant_id=$1 AND (lineage_id=$2 OR source_incarnation=$3))")
            .bind(scope.tenant_id).bind(source.lineage).bind(p.source_incarnation_id).fetch_one(&mut *a.tx).await?;
        if erased {
            return Err(Error::Denied);
        }
        let id = Uuid::new_v4();
        let app = Applicability::BusinessContext { scope: p.clone() };
        sqlx::query("INSERT INTO memory_capture_sources(id,binding_id,actor_id,observation,agent,source_kind,incarnation,lineage,excluded,internal,client_version,business_applicability,run_id) VALUES($1,$2,$3,$4,'specialist','business',$5,$6,$7,$8,1,$9,$10)")
            .bind(id).bind(scope.binding_id).bind(scope.actor_id).bind(serde_json::to_value(&app)?)
            .bind(p.source_incarnation_id).bind(source.lineage).bind(source.excluded).bind(source.internal)
            .bind(serde_json::to_value(p)?).bind(match p.resource { BusinessResource::Run { run_id, .. } => Some(run_id), _ => None })
            .execute(&mut *a.tx).await?;
        a.advance().await?;
        a.commit().await?;
        Ok(id)
    }
    /// A source revision change or exclusion invalidates prior byte admissions,
    /// candidates and cache snapshots. Erased incarnations never return.
    pub async fn revise_business(
        &self,
        scope: &Scope,
        fence: &Fence,
        id: Uuid,
        previous: &BusinessApplicability,
        current: &BusinessApplicability,
        excluded: bool,
    ) -> Result<()> {
        current.validate().map_err(|_| Error::Invalid)?;
        if !current.revision_known()
            || previous.source_incarnation_id != current.source_incarnation_id
            || previous.context_id != current.context_id
            || previous.owner_id != current.owner_id
            || previous.customer_id != current.customer_id
        {
            return Err(Error::Invalid);
        }
        let same_resource = match (&previous.resource, &current.resource) {
            (
                BusinessResource::ExternalObject {
                    account_id: a,
                    object_id: o,
                    ..
                },
                BusinessResource::ExternalObject {
                    account_id: b,
                    object_id: p,
                    ..
                },
            ) => a == b && o == p,
            (a, b) => a == b,
        };
        if !same_resource || previous.attestation != current.attestation {
            return Err(Error::Denied);
        }
        let mut a = self.store.access(scope, fence, "remember", false).await?;
        if !a.business.as_ref().is_some_and(|b| {
            b.attestation_matches(current)
                && current.owner_id == b.owner
                && current.customer_id == b.customer
                && current.context_revision == b.context_revision
                && current.grant_revision == b.grant_revision
        }) {
            return Err(Error::Denied);
        }
        let n = sqlx::query("UPDATE memory_capture_sources SET business_applicability=$5,observation=$6,excluded=$7 WHERE id=$1 AND binding_id=$2 AND actor_id=$3 AND business_applicability=$4 AND source_kind='business' AND NOT erased")
            .bind(id).bind(scope.binding_id).bind(scope.actor_id).bind(serde_json::to_value(previous)?)
            .bind(serde_json::to_value(current)?).bind(serde_json::to_value(Applicability::BusinessContext{scope:current.clone()})?).bind(excluded)
            .execute(&mut *a.tx).await?.rows_affected();
        if n != 1 {
            return Err(Error::Conflict);
        }
        a.advance().await?;
        a.commit().await
    }
    /// Mint ordinary write admission from a successfully captured source span.
    /// Provenance is hydrated from the handoff, never accepted in tool arguments.
    pub async fn business_write_admission(
        &self,
        scope: &Scope,
        fence: &Fence,
        handoff: Uuid,
    ) -> Result<Uuid> {
        let mut a = self.store.access(scope, fence, "remember", true).await?;
        a.learning()?;
        let row = sqlx::query("SELECT h.observation,s.incarnation,s.lineage,s.id FROM memory_capture_handoffs h JOIN memory_capture_sources s ON s.id=h.source_id JOIN memory_capture_admissions ca ON ca.id=h.admission_id WHERE h.id=$1 AND s.binding_id=$2 AND s.actor_id=$3 AND s.source_kind='business' AND h.payload IS NOT NULL AND NOT s.erased AND NOT s.excluded AND NOT s.internal AND NOT ca.revoked AND ca.fence=$4 AND ca.expires_at>clock_timestamp() FOR SHARE OF h,s,ca")
            .bind(handoff).bind(scope.binding_id).bind(scope.actor_id).bind(serde_json::to_value(fence)?).fetch_optional(&mut *a.tx).await?.ok_or(Error::Denied)?;
        let app = applicability(row.try_get("observation")?)?;
        let Applicability::BusinessContext { scope: provenance } = &app else {
            return Err(Error::Denied);
        };
        a.business_source(provenance).await?;
        let incarnation = provenance.source_incarnation_id;
        let credential = a.credential().await?;
        let id = Uuid::new_v4();
        let source = Source {
            id: format!("memsrc_{}", Uuid::new_v4()),
            incarnation_id: provenance.source_incarnation_id,
            source_type: "memory_episodic".into(),
            source_id: handoff.to_string(),
            trust_tier: "derived_untrusted".into(),
            source_authority: "agent".into(),
            excerpt_ref: None,
            evidence_note: Some("Attested business handoff".into()),
            metadata: json!({"applicability":app,"source_id":row.try_get::<Uuid,_>("id")?}),
            created_at: crate::memory::store::items::formatted(OffsetDateTime::now_utc()),
            extensions: Default::default(),
        };
        sqlx::query("INSERT INTO memory_write_admissions(id,binding_id,actor_id,credential_id,fence,observation,sources,source_incarnations,auto_promote,expires_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,false,clock_timestamp()+interval '15 minutes')")
            .bind(id).bind(scope.binding_id).bind(scope.actor_id).bind(credential).bind(serde_json::to_value(fence)?)
            .bind(serde_json::to_value(app)?).bind(serde_json::to_value(vec![source])?).bind(vec![incarnation])
            .execute(&mut *a.tx).await?;
        a.commit().await?;
        Ok(id)
    }
}
