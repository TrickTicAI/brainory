use super::*;
impl ItemStore {
    pub async fn preview_candidate_applicability(
        &self,
        scope: &Scope,
        fence: &Fence,
        id: &str,
        target: Applicability,
    ) -> Result<crate::memory::store::items::Preview> {
        let mut a = self
            .access(scope, fence, "memory.manage_content", true)
            .await?;
        let c = a.candidate(id).await?;
        let mut record = c.proposal.record.clone();
        record.applicability = target.clone();
        a.authorize_record(&record)?;
        a.verify_observation(&record).await?;
        let preview = a
            .preview(
                "applicability",
                json!({"candidate":c,"target_applicability":target}),
            )
            .await?;
        a.commit().await?;
        Ok(preview)
    }
    pub async fn review_candidate(
        &self,
        scope: &Scope,
        fence: &Fence,
        id: &str,
        key: &str,
        review: Review,
    ) -> Result<Value> {
        let mut a = self
            .access(scope, fence, "memory.manage_content", true)
            .await?;
        let digest = a.request_mac(&json!({"operation":"review","id":id,"review":review}))?;
        if let Some(v) = a.replay(key, &digest).await? {
            a.commit().await?;
            return Ok(v);
        }
        let mut c = a.candidate(id).await?;
        // EX-14: the owner undoes an automatic rejection by promoting it.
        let restore = c.status == "rejected" && review.action == "promote";
        if c.revision != review.expected_revision
            || !(matches!(c.status.as_str(), "pending" | "deferred") || restore)
            || c.proposal
                .record
                .extensions
                .get("metrix_candidate")
                .is_some_and(|source| !source["archived_at"].is_null())
        {
            return Err(Error::Conflict);
        }
        if restore {
            // The proposal's write admission may have expired since; erasure
            // still wins, and a correction still needs its current target.
            a.restorable(&c).await?;
        } else if matches!(review.action.as_str(), "promote" | "merge") {
            a.candidate_admission(&c).await?;
        }
        let desired = review
            .applicability
            .clone()
            .unwrap_or_else(|| c.proposal.record.applicability.clone());
        let target_scope = if matches!(review.action.as_str(), "promote" | "merge") {
            if let Some(t) = &c.proposal.target {
                Some(a.current_target(t).await?.record.applicability)
            } else {
                None
            }
        } else {
            None
        };
        if desired != c.proposal.record.applicability
            || target_scope.is_some_and(|before| before != desired)
        {
            let confirmation = review
                .applicability_confirmation
                .as_ref()
                .ok_or(Error::Denied)?;
            a.confirm(
                "applicability",
                confirmation,
                &json!({"candidate":c,"target_applicability":desired}),
            )
            .await?;
            c.proposal.record.applicability = desired;
            a.authorize_record(&c.proposal.record)?;
            a.verify_observation(&c.proposal.record).await?;
        }

        let mut result = match review.action.as_str() {
            "promote" => a.promote(&c, Some(scope.actor_id)).await?,
            "merge" => {
                let target = review.merge_target.as_ref().ok_or(Error::Invalid)?;
                let v = a.current_target(target).await?;
                if v.record.applicability != c.proposal.record.applicability {
                    return Err(Error::Denied);
                }
                // Merge links retained candidate evidence to an unchanged target;
                // it cannot rewrite target truth or bypass correction review.
                a.finish_candidate(
                    &c,
                    "merged",
                    Some(&target.id),
                    json!({"target":target,"sources":c.proposal.sources}),
                )
                .await?;
                json!({"candidate_id":id,"memory_item_id":target.id,"status":"merged"})
            }
            "reject" | "defer" => {
                let status = if review.action == "reject" {
                    "rejected"
                } else {
                    "deferred"
                };
                a.finish_candidate(&c, status, None, json!({"review":review}))
                    .await?;
                json!({"candidate_id":id,"status":status})
            }
            _ => return Err(Error::Invalid),
        };
        let current = a.candidate(id).await?;
        result["candidate"] = super::view::candidate_wire(&current, scope)?;
        result["review"]=sqlx::query_scalar::<_,Value>("SELECT jsonb_build_object('id',id,'memory_candidate_id',candidate_id,'reviewer_actor_id',actor_id,'decision',action,'metadata',payload,'created_at',created_at) FROM memory_write_reviews WHERE candidate_id=$1 ORDER BY created_at DESC,id DESC LIMIT 1").bind(id).fetch_one(&mut *a.tx).await?;
        a.advance().await?;
        let result = a
            .save_receipt(key, &digest, vec![id.into()], result)
            .await?;
        a.commit().await?;
        Ok(result)
    }
}
impl Access {
    pub(in crate::memory) async fn promote(
        &mut self,
        c: &Candidate,
        owner_reviewer: Option<Uuid>,
    ) -> Result<Value> {
        self.promote_checked(c, owner_reviewer, false).await
    }
    /// `no_duplicate`: this transaction, which holds the project, has already searched
    /// for memories that say the same and found none. The very same text would have been
    /// one of them, so it is not searched for again.
    pub(super) async fn promote_checked(
        &mut self,
        c: &Candidate,
        owner_reviewer: Option<Uuid>,
        no_duplicate: bool,
    ) -> Result<Value> {
        let owner_approved = owner_reviewer.is_some();
        if self.scope.scope_type == "business_context" {
            self.learning()?;
        }
        let restore = owner_approved && c.status == "rejected";
        if !matches!(c.status.as_str(), "pending" | "deferred") && !restore {
            return Err(Error::Conflict);
        }
        if restore {
            self.restorable(c).await?;
        } else {
            self.candidate_admission(c).await?;
        }
        if c.owner_required && !owner_approved {
            return Err(Error::Denied);
        }
        // Recheck at publication, after any model delay. A competing accepted
        // version exactly says this (including qualifiers): the proposal merges into it as evidence
        // (EX-14), retained and restorable, never owner merge work.
        if !owner_approved && !no_duplicate && c.proposal.target.is_none() && !c.proposal.forget {
            if let Some(target) = self.exact_duplicate_target(&c.proposal.record).await? {
                let current = self.current_target(&target).await?;
                let reference = memory_protocol::memory::jobs::Reference {
                    scope: self.scope.clone(),
                    fence: self.fence.clone(),
                    egress_revision: 0,
                    workspace_id: None,
                    observation_id: None,
                    purpose: memory_protocol::memory::jobs::Purpose::Learning,
                    sources: vec![],
                };
                let parents = [
                    c.proposal.record.lineage_parents.clone(),
                    vec![c.proposal.record.lineage_id],
                ]
                .concat();
                use crate::memory::jobs::processing::consolidation::formation;
                let reinforced = formation::reinforce(
                    &mut self.tx,
                    &reference,
                    &current.record,
                    &c.proposal.sources,
                    &parents,
                )
                .await
                .map_err(|_| Error::Conflict)?;
                if reinforced == formation::Reinforced::SourceLimit {
                    // EX-290: said once is enough; no source is claimed.
                    self.finish_candidate(
                        c,
                        "rejected",
                        None,
                        json!({"policy":super::settle::POLICY,"reason":formation::SOURCE_LIMIT,"target":target,"source_attached":false,"terminal":true}),
                    )
                    .await?;
                    return Ok(
                        json!({"candidate_id":c.id,"status":"rejected","duplicate_target":target}),
                    );
                }
                self.finish_candidate(
                    c,
                    "merged",
                    Some(&target.id),
                    json!({"policy":super::settle::POLICY,"reason":"duplicate_of_live_memory","target":target,"sources":c.proposal.sources,"terminal":true}),
                )
                .await?;
                return Ok(
                    json!({"candidate_id":c.id,"memory_item_id":target.id,"status":"merged","duplicate_target":target}),
                );
            }
        }
        let now = OffsetDateTime::now_utc();
        let now = now
            .replace_nanosecond(now.nanosecond() / 1000 * 1000)
            .map_err(|_| Error::Invalid)?;
        let mut r = c.proposal.record.clone();
        let mut sources = c.proposal.sources.clone();
        if let Some(t) = &c.proposal.target {
            let before = self.current_target(t).await?;
            if before.record.requires_owner() && !owner_approved {
                return Err(Error::Denied);
            }
            if before.record.applicability != r.applicability && !owner_approved {
                return Err(Error::Denied);
            }
            r.lineage_id = before.record.lineage_id;
            r.lineage_parents = before.record.lineage_parents.clone();
            r.predecessor_id = Some(before.record.id.clone());
            r.revision = before.record.revision + 1;
            r.aliases = before.record.aliases.clone();
            r.pinned = before.record.pinned;
            r.recorded_from = formatted(
                now.max(timestamp(&before.record.recorded_from)? + time::Duration::microseconds(1)),
            );
            sources.extend(before.sources);
            if c.proposal.forget {
                r = Record {
                    status: "archived".into(),
                    ..r
                };
            }
            crate::memory::domain::policy::validate_edit(&before.record, &r)?;
            sqlx::query("UPDATE memory_item_versions SET recorded_until=$3,successor_id=$4,is_latest=false WHERE tenant_id=$1 AND id=$2 AND is_latest")
                .bind(self.scope.tenant_id).bind(&t.id).bind(timestamp(&r.recorded_from)?).bind(&r.id).execute(&mut *self.tx).await?;
        } else {
            r.recorded_from = formatted(now);
        }
        r.created_at = r.recorded_from.clone();
        r.read_only = owner_approved;
        r.originating_candidate_id = Some(c.id.clone());
        r.review_status = "approved".into();
        r.verified_at = Some(r.recorded_from.clone());
        r.policy_epochs = self.fence.policy_epochs.clone();
        // Preserve original trust provenance; approval is separate evidence.
        if r.trust_tier == "derived_untrusted" {
            r.trust_tier = "derived_trusted".into();
        }
        if c.proposal.forget {
            r.status = "archived".into();
        } else {
            r.status = "active".into();
        }
        validate_owner_edit(&r)?;
        sources.push(Source{id:format!("memsrc_{}",Uuid::new_v4()),incarnation_id:Uuid::new_v4(),source_type:"memory_review".into(),source_id:c.id.clone(),trust_tier:"owner".into(),source_authority:"owner".into(),excerpt_ref:None,evidence_note:None,metadata:json!({"candidate":c,"reviewer":owner_reviewer,"executor":self.scope.actor_id,"owner_approved":owner_approved}),created_at:r.created_at.clone(),extensions:Default::default()});
        // Link the candidate's standalone lineage to the promoted lineage, so
        // candidate erasure fences every materialization and its source copies.
        if r.lineage_id != c.proposal.record.lineage_id {
            sqlx::query("INSERT INTO memory_item_derivations(tenant_id,child,parent) VALUES($1,$2,$3) ON CONFLICT DO NOTHING")
                .bind(self.scope.tenant_id).bind(r.lineage_id).bind(c.proposal.record.lineage_id).execute(&mut *self.tx).await?;
        }
        let id = r.id.clone();
        self.insert(&Version {
            record: r,
            sources,
            recorded_until: None,
            successor_id: None,
        })
        .await?;
        self.finish_candidate(
            c,
            "promoted",
            Some(&id),
            json!({"candidate":c,"owner_approved":owner_approved,"owner_reviewer":owner_reviewer}),
        )
        .await?;
        Ok(json!({"candidate_id":c.id,"memory_item_id":id,"status":"promoted"}))
    }
    /// An automatically rejected proposal the owner restores: erasure fences
    /// still apply, its write admission must not have been revoked, excluded
    /// or fenced by a pause or policy change (only its expiry is waived), and
    /// a correction's target must still be current.
    async fn restorable(&mut self, c: &Candidate) -> Result<()> {
        let mut lineages = c.proposal.record.lineage_parents.clone();
        lineages.push(c.proposal.record.lineage_id);
        let sources: Vec<_> = c
            .proposal
            .sources
            .iter()
            .map(|s| s.incarnation_id)
            .collect();
        self.check_write_fences(&lineages, &sources).await?;
        if let Some(id) = c.proposal.admission_id {
            let standing:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_write_admissions WHERE id=$1 AND binding_id=$2 AND fence=$3 AND NOT excluded AND revoked_at IS NULL FOR SHARE)")
                .bind(id).bind(self.scope.binding_id).bind(serde_json::to_value(&self.fence)?).fetch_one(&mut *self.tx).await?;
            if !standing {
                return Err(Error::Conflict);
            }
        }
        if let Some(t) = &c.proposal.target {
            self.current_target(t).await?;
        }
        Ok(())
    }
    pub(in crate::memory) async fn finish_candidate(
        &mut self,
        c: &Candidate,
        status: &str,
        result: Option<&str>,
        mut evidence: Value,
    ) -> Result<()> {
        evidence["executor"] = json!(self.scope.actor_id);
        evidence["executor_kind"] = json!(self.scope.actor_kind);
        sqlx::query("UPDATE memory_write_candidates SET status=$3,result_id=$4,revision=revision+1 WHERE binding_id=$1 AND id=$2")
            .bind(self.scope.binding_id).bind(&c.id).bind(status).bind(result).execute(&mut *self.tx).await?;
        sqlx::query("INSERT INTO memory_write_reviews(id,candidate_id,actor_id,action,payload) VALUES($1,$2,$3,$4,$5)")
            .bind(Uuid::new_v4()).bind(&c.id).bind(self.scope.actor_id).bind(status).bind(evidence).execute(&mut *self.tx).await?;
        Ok(())
    }
}
