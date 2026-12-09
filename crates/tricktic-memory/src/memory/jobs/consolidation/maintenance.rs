use super::*;
impl Consolidation {
    /// Bounded, explicit sweep. Age never grants permission to approve a fact.
    /// Owner-required documents/conflicts/sensitive candidates remain actionable.
    pub async fn sweep(&self, s: &Scope, f: &Fence) -> jobs::Result<Value> {
        let mut a = self.store.access(s, f, "remember", true).await?;
        a.learning()?;
        let rows=sqlx::query("SELECT DISTINCT c.id,c.payload,c.created_at FROM memory_write_candidates c JOIN memory_consolidation_decisions d ON d.candidate_id=c.id WHERE c.binding_id=$1 AND c.payload IS NOT NULL AND c.status IN ('pending','deferred') AND c.sensitivity=ANY($2) AND c.payload->>'owner_required'='false' AND NOT c.owner_action_required AND (c.created_at<=clock_timestamp()-interval '7 days' OR c.payload#>>'{proposal,record,scope_type}' IN ('task','run') OR c.payload#>>'{proposal,record,metadata,promotion_eligibility,eligible}'='false' OR c.payload#>>'{proposal,record,metadata,consolidation_batch_kind}'='direct_handoff' OR lower(ltrim(c.payload#>>'{proposal,record,title}')) LIKE 'consolidated: working-set handoff%' OR lower(ltrim(c.payload#>>'{proposal,record,content}')) LIKE 'summary:%') ORDER BY c.created_at,c.id LIMIT 100")
            .bind(s.binding_id).bind(&s.sensitivities).fetch_all(&mut *a.tx).await?;
        let mut rejected = 0;
        let promoted_untrusted = 0;
        for row in rows {
            let c: Candidate = serde_json::from_value(row.try_get("payload")?)?;
            a.authorize_record(&c.proposal.record)?;
            if c.owner_required {
                continue;
            }
            let age = OffsetDateTime::now_utc() - row.try_get::<OffsetDateTime, _>("created_at")?;
            let q: Option<wire::Quality> =
                serde_json::from_value(c.proposal.record.metadata["independent_quality"].clone())?;
            let used:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_retrieval_receipts WHERE binding_id=$1 AND purpose='recall' AND NOT invalidated AND selection @> jsonb_build_array(jsonb_build_object('id',$2::text)))")
                .bind(s.binding_id).bind(&c.id).fetch_one(&mut *a.tx).await?;
            // EXUSE-45 replaces age-based promotion with an independent
            // second opinion. Unavailable judges leave an actionable queue;
            // elapsed time never approves or silently rejects an unsure fact.
            if q.as_ref()
                .is_some_and(|q| q.verdict == wire::Verdict::Unsure)
            {
                continue;
            }
            let reason = if crate::memory::candidates::policy::narration(&c.proposal.record) {
                Some("episodic_narration_only")
            } else if matches!(c.proposal.record.scope_type.as_str(), "task" | "run") {
                Some("task_scope_lane_retired")
            } else if age >= time::Duration::days(14) && !used {
                Some("unused_consolidation_candidate_ttl_expired")
            } else if age >= time::Duration::days(7) {
                Some(match q {
                    None => "unscored_ttl_expired",
                    Some(q) if q.score < 0.50 => "subfloor_ttl_expired",
                    Some(q) if q.score < 0.55 => "midband_ttl_expired",
                    _ => "guarded_ttl_expired",
                })
            } else {
                None
            };
            if let Some(reason) = reason {
                // Candidate payloads remain immutable; current status/reviews
                // carry terminal disposition, retaining archived source history.
                let reference = Reference {
                    scope: s.clone(),
                    fence: f.clone(),
                    egress_revision: 0,
                    workspace_id: None,
                    observation_id: None,
                    purpose: memory_protocol::memory::jobs::Purpose::Learning,
                    sources: vec![],
                };
                write::finish(
                    &mut a.tx,
                    &reference,
                    &c,
                    "rejected",
                    None,
                    json!({"policy":POLICY,"reason":reason,"terminal":true}),
                )
                .await?;
                rejected += 1;
            }
        }
        let versions:Vec<Value>=sqlx::query_scalar("SELECT payload FROM memory_item_versions v WHERE binding_id=$1 AND is_latest AND status='active' AND payload IS NOT NULL AND sensitivity=ANY($2) AND payload->>'created_by_actor_type' IN ('memory_consolidation_worker','memory_reflection_worker','memory_distill_quality_judge') AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences e WHERE e.tenant_id=v.tenant_id AND e.lineage_id=v.lineage_id) AND coalesce((v.payload->>'pinned')::boolean,false)=false AND coalesce((v.payload->>'read_only')::boolean,false)=false AND v.payload->>'trust_tier'<>'owner' AND ((v.created_at<=clock_timestamp()-interval '30 days' AND NOT EXISTS(SELECT 1 FROM memory_retrieval_receipts rr WHERE rr.binding_id=v.binding_id AND rr.purpose='recall' AND NOT rr.invalidated AND rr.selection @> jsonb_build_array(jsonb_build_object('id',v.id)))) OR v.payload#>>'{metadata,promotion_eligibility,eligible}'='false' OR v.payload#>>'{metadata,consolidation_batch_kind}'='direct_handoff' OR lower(ltrim(v.payload->>'title')) LIKE 'consolidated: working-set handoff%' OR lower(ltrim(v.payload->>'content')) LIKE 'summary:%') ORDER BY id LIMIT 100 FOR UPDATE OF v")
            .bind(s.binding_id).bind(&s.sensitivities).fetch_all(&mut *a.tx).await?;
        let mut archived = 0;
        for value in versions {
            let before: Record = serde_json::from_value(value)?;
            a.authorize_record(&before)?;
            if before.requires_owner() {
                continue;
            }
            let used:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_retrieval_receipts WHERE binding_id=$1 AND purpose='recall' AND NOT invalidated AND selection @> jsonb_build_array(jsonb_build_object('id',$2::text)))")
                .bind(s.binding_id).bind(&before.id).fetch_one(&mut *a.tx).await?;
            if !crate::memory::candidates::policy::narration(&before)
                && (used
                    || OffsetDateTime::now_utc()
                        - domain::timestamp(&before.created_at)
                            .map_err(|_| jobs::Error::Invalid)?
                        < time::Duration::days(30))
            {
                continue;
            }
            // Use the core version-writing path: archive is a retained successor,
            // never a DELETE or in-place edit of the original content snapshot.
            let reference = Reference {
                scope: s.clone(),
                fence: f.clone(),
                egress_revision: 0,
                workspace_id: None,
                observation_id: None,
                purpose: memory_protocol::memory::jobs::Purpose::Learning,
                sources: vec![],
            };
            write::archive(&mut a.tx, &reference, &before, None).await?;
            archived += 1;
        }
        if rejected > 0 || archived > 0 || promoted_untrusted > 0 {
            a.advance().await?;
        }
        a.commit().await?;
        Ok(
            json!({"rejected":rejected,"archived":archived,"promoted_untrusted":promoted_untrusted,"policy":POLICY}),
        )
    }
}
