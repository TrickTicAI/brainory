//! EX-65: use one memory in every project (a scope promotion), or for the
//! whole project when it applied to one workspace. A reviewed owner mutation:
//! an exact preview, then a confirmed successor that keeps the lineage, the
//! predecessor link, every source and the trust it had, recorded as a write
//! decision. Spec: `docs/specs/memory-controls-v1.md`.
use super::*;
use hmac::{Hmac, Mac};
use sha2::Sha256;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ScopeReceipt {
    pub receipt_id: Uuid,
    pub promotion_id: Uuid,
    pub item_id: String,
    pub replayed: bool,
}

/// Whether the target is the owner's own memory (every project) rather than
/// the item's own project.
fn everywhere(target: &Scope) -> bool {
    target.scope_type == "global_user"
}

impl ItemStore {
    /// What promoting `id` to `target` would do, held as a ten-minute preview.
    pub async fn scope_preview(
        &self,
        scope: &Scope,
        fence: &Fence,
        id: &str,
        expected: i64,
        target: (&Scope, &Fence),
    ) -> Result<Preview> {
        let mut a = self
            .access(scope, fence, "memory.manage_content", true)
            .await?;
        let (_, payload) = a
            .scope_plan(id, expected, target, self.context().fixture())
            .await?;
        let preview = a.preview("scope_promotion", payload).await?;
        a.commit().await?;
        Ok(preview)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn scope_promote(
        &self,
        scope: &Scope,
        fence: &Fence,
        id: &str,
        expected: i64,
        target: (&Scope, &Fence),
        confirmation: Confirmation,
        request_id: Uuid,
        idempotency: &str,
    ) -> Result<ScopeReceipt> {
        if idempotency.is_empty() || idempotency.len() > 128 {
            return Err(Error::Invalid);
        }
        let (target_scope, target_fence) = target;
        let mut a = self
            .access(scope, fence, "memory.manage_content", true)
            .await?;
        let mut mac =
            Hmac::<Sha256>::new_from_slice(a.secret.as_bytes()).map_err(|_| Error::Invalid)?;
        mac.update(&serde_json::to_vec(&(
            "scope_promotion",
            id,
            expected,
            target_scope.binding_id,
            &confirmation,
        ))?);
        let digest = hex::encode(mac.finalize().into_bytes());
        let saved:Option<(Option<String>,Uuid,Option<String>)>=sqlx::query_as("SELECT request_mac,receipt_id,result_id FROM memory_item_receipts WHERE binding_id=$1 AND actor_id=$2 AND authority_epoch=$3 AND idempotency_key=$4")
            .bind(scope.binding_id).bind(scope.actor_id).bind(scope.authority_epoch).bind(idempotency).fetch_optional(&mut *a.tx).await?;
        if let Some((mac, receipt_id, result)) = saved {
            if mac.as_deref() != Some(&digest) {
                return Err(Error::Conflict);
            }
            let promotion: Uuid = sqlx::query_scalar(
                "SELECT id FROM memory_scope_promotions WHERE tenant_id=$1 AND source_item_id=$2",
            )
            .bind(scope.tenant_id)
            .bind(id)
            .fetch_one(&mut *a.tx)
            .await?;
            a.commit().await?;
            return Ok(ScopeReceipt {
                receipt_id,
                promotion_id: promotion,
                item_id: result.ok_or(Error::NotFound)?,
                replayed: true,
            });
        }
        let (before, payload) = a
            .scope_plan(id, expected, target, self.context().fixture())
            .await?;
        a.confirm("scope_promotion", &confirmation, &payload)
            .await?;
        if payload["conflicts"]
            .as_array()
            .is_some_and(|c| !c.is_empty())
        {
            return Err(Error::Conflict);
        }
        let promotion = Uuid::new_v4();
        let mut after = before.record.clone();
        after.id = format!("mem_{}", Uuid::new_v4());
        after.predecessor_id = Some(before.record.id.clone());
        after.revision = before.record.revision + 1;
        let boundary = OffsetDateTime::now_utc()
            .max(timestamp(&before.record.recorded_from)? + time::Duration::microseconds(1));
        let boundary = boundary
            .replace_nanosecond(boundary.nanosecond() / 1000 * 1000)
            .map_err(|_| Error::Invalid)?;
        after.recorded_from = formatted(boundary);
        after.created_at = after.recorded_from.clone();
        after.policy_epochs = target_fence.policy_epochs.clone();
        if everywhere(target_scope) {
            after.scope_type = target_scope.scope_type.clone();
            after.scope_id = target_scope.upstream_project_id.clone();
            after.applicability = Applicability::OwnerPreference;
        } else {
            after.applicability = Applicability::Project {
                repository_id: scope.repository_id.ok_or(Error::Invalid)?,
            };
        }
        after.applicability_revision = before.record.applicability_revision + 1;
        // Trust, review state and authorship stay as they were: widening where
        // a memory applies is not a new judgment of what it says.
        after.extensions.insert(
            "scope_promotion".into(),
            serde_json::json!({
                "id": promotion,
                "from": {"type": before.record.scope_type, "id": before.record.scope_id},
                "by": scope.actor_id,
                "at": after.recorded_from,
            }),
        );
        policy::validate_edit(&before.record, &after)?;
        sqlx::query("UPDATE memory_item_versions SET recorded_until=$3,successor_id=$4,is_latest=false WHERE tenant_id=$1 AND id=$2 AND is_latest")
            .bind(scope.tenant_id).bind(id).bind(boundary).bind(&after.id).execute(&mut *a.tx).await?;
        let mut sources = before.sources;
        sources.push(Source {
            id: format!("memsrc_{}", Uuid::new_v4()),
            incarnation_id: Uuid::new_v4(),
            source_type: "scope_promotion".into(),
            source_id: promotion.to_string(),
            trust_tier: "owner".into(),
            source_authority: "owner".into(),
            excerpt_ref: Some("owner_scope_promotion".into()),
            evidence_note: None,
            metadata: serde_json::json!({"reviewer": scope.actor_id, "from_binding": scope.binding_id, "to_binding": target_scope.binding_id}),
            created_at: after.recorded_from.clone(),
            extensions: Default::default(),
        });
        let version = Version {
            record: after,
            sources,
            recorded_until: None,
            successor_id: None,
        };
        // The successor belongs to the target binding; its admission was
        // checked in this transaction by scope_plan.
        let source_scope = std::mem::replace(&mut a.scope, target_scope.clone());
        let source_fence = std::mem::replace(&mut a.fence, target_fence.clone());
        let inserted = a.insert(&version).await;
        let advanced = match inserted {
            Ok(()) if everywhere(target_scope) => a.advance().await,
            other => other,
        };
        a.scope = source_scope;
        a.fence = source_fence;
        advanced?;
        a.advance().await?;
        let receipt_id = Uuid::new_v4();
        sqlx::query("INSERT INTO memory_item_receipts(binding_id,actor_id,authority_epoch,idempotency_key,request_id,receipt_id,request_mac,lineage_id,result_id,operation) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,'scope_promotion')")
            .bind(scope.binding_id).bind(scope.actor_id).bind(scope.authority_epoch).bind(idempotency).bind(request_id).bind(receipt_id).bind(digest).bind(version.record.lineage_id).bind(&version.record.id).execute(&mut *a.tx).await?;
        sqlx::query("INSERT INTO memory_scope_promotions(id,tenant_id,source_binding_id,target_binding_id,actor_id,lineage_id,source_item_id,result_item_id) VALUES($1,$2,$3,$4,$5,$6,$7,$8)")
            .bind(promotion).bind(scope.tenant_id).bind(scope.binding_id).bind(target_scope.binding_id).bind(scope.actor_id).bind(version.record.lineage_id).bind(id).bind(&version.record.id)
            .execute(&mut *a.tx).await?;
        recheck_grant(&mut a.tx, target_scope).await?;
        a.commit().await?;
        Ok(ScopeReceipt {
            receipt_id,
            promotion_id: promotion,
            item_id: version.record.id,
            replayed: false,
        })
    }
}

impl Access {
    /// The checked plan both steps share. Its JSON is the preview payload the
    /// confirmation must match exactly.
    async fn scope_plan(
        &mut self,
        id: &str,
        expected: i64,
        (target, target_fence): (&Scope, &Fence),
        fixture: bool,
    ) -> Result<(Version, Value)> {
        let stored = self.stored(id).await?;
        if stored.recorded_until.is_some() || stored.revision != expected {
            return Err(Error::Conflict);
        }
        let before = self.hydrate(stored).await?;
        let r = &before.record;
        if r.status != "active"
            || r.deleted_at.is_some()
            || matches!(r.kind.as_str(), "pointer" | "procedural")
            || self.scope.scope_type != "project"
        {
            return Err(Error::Invalid);
        }
        if r.sensitivity == "sensitive"
            && !crate::memory::service::sensitive_promotion_allowed(&mut self.tx, &self.scope)
                .await?
        {
            return Err(Error::Denied);
        }
        let target_applicability = if everywhere(target) {
            if target.tenant_id != self.scope.tenant_id
                || target.actor_id != self.scope.actor_id
                || target.upstream_project_id != self.scope.upstream_owner_id
                || !target.sensitivities.contains(&r.sensitivity)
            {
                return Err(Error::Denied);
            }
            validate_secondary_management(&mut self.tx, target, target_fence, fixture).await?;
            Applicability::OwnerPreference
        } else {
            // The same project: a workspace fact becomes a project fact.
            if target != &self.scope || !matches!(r.applicability, Applicability::Workspace { .. })
            {
                return Err(Error::Invalid);
            }
            Applicability::Project {
                repository_id: self.scope.repository_id.ok_or(Error::Invalid)?,
            }
        };
        // A current memory there about the same thing must be resolved first.
        let conflicts: Vec<(String, i64)> = match (&r.entity_id, &r.attribute_key) {
            (Some(entity), Some(attribute)) => sqlx::query_as("SELECT v.id,v.revision FROM memory_item_versions v WHERE v.tenant_id=$1 AND v.binding_id=$2 AND v.is_latest AND v.status='active' AND v.payload IS NOT NULL AND v.entity_id=$3 AND v.attribute_key=$4 AND v.applicability_key=$2 AND v.lineage_id<>$5 ORDER BY v.id LIMIT 50")
                .bind(target.tenant_id).bind(target.binding_id).bind(entity).bind(attribute).bind(r.lineage_id)
                .fetch_all(&mut *self.tx).await?,
            _ => vec![],
        };
        let payload = serde_json::json!({
            "id": id,
            "expected_revision": expected,
            "target_scope": {"type": target.scope_type, "id": target.upstream_project_id},
            "target_binding": target.binding_id,
            "source_applicability": r.applicability,
            "target_applicability": target_applicability,
            "sources": before.sources.iter().map(|s| s.id.clone()).collect::<Vec<_>>(),
            "conflicts": conflicts.iter().map(|(id, revision)| serde_json::json!({"id": id, "revision": revision})).collect::<Vec<_>>(),
            "retrieval_effect": if everywhere(target) { "every_project" } else { "whole_project" },
        });
        Ok((before, payload))
    }
}
