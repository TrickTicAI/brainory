//! Exact candidate-set approval, credential ownership and atomic execution.
use crate::memory::{
    candidates::Candidate,
    store::items::{Access, Error, ItemStore, Result},
};
use memory_protocol::{
    memory::{ActorKind, Fence, Scope},
    Uuid,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::Row;
use time::OffsetDateTime;
pub mod digest;
use digest::{memory_promotion_batch_digest, MemoryPromotionCandidateSnapshot};
#[derive(Debug, Serialize, Deserialize)]
pub struct Approval {
    pub id: Uuid,
    pub state: String,
    pub revision: i64,
    pub digest: Option<String>,
    pub candidate_ids: Vec<String>,
    pub expires_at: String,
}
impl ItemStore {
    pub async fn list_promotions(
        &self,
        scope: &Scope,
        fence: &Fence,
        snapshot: Option<i64>,
        after: Option<Uuid>,
        limit: i64,
    ) -> Result<Value> {
        if !(1..=200).contains(&limit) {
            return Err(Error::Invalid);
        }
        let mut a = self.access(scope, fence, "memory.inspect", false).await?;
        if after.is_some() && snapshot != Some(a.snapshot) {
            return Err(Error::Expired);
        }
        let mut items:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('id',p.id,'request_id',p.id,'state',CASE WHEN p.state IN ('pending','approved') AND p.expires_at<=clock_timestamp() THEN 'expired' ELSE p.state END,'revision',p.revision,'digest',p.digest,'candidate_ids',p.candidate_ids,'expires_at',p.expires_at,'reviewer_id',p.reviewer_id) FROM memory_write_approvals p WHERE p.binding_id=$1 AND ($2::uuid IS NULL OR p.id>$2) AND NOT EXISTS(SELECT 1 FROM memory_write_candidates c WHERE c.id=ANY(p.candidate_ids) AND NOT c.sensitivity=ANY($3)) ORDER BY p.id LIMIT $4")
            .bind(scope.binding_id).bind(after).bind(&scope.sensitivities).bind(limit+1).fetch_all(&mut *a.tx).await?;
        let more = items.len() > limit as usize;
        items.truncate(limit as usize);
        let cursor = if more {
            items.last().map(|v| v["id"].clone())
        } else {
            None
        };
        let result = json!({"items":items,"next_cursor":cursor,"snapshot_revision":a.snapshot});
        a.commit().await?;
        Ok(result)
    }

    pub async fn request_promotion(
        &self,
        scope: &Scope,
        fence: &Fence,
        key: &str,
        mut ids: Vec<String>,
        ttl: i64,
    ) -> Result<Value> {
        if ids.is_empty() || ids.len() > 50 || !(1..=86400).contains(&ttl) {
            return Err(Error::Invalid);
        }
        ids.sort();
        if ids.windows(2).any(|w| w[0] == w[1]) {
            return Err(Error::Invalid);
        }
        let cap = if scope.actor_kind == ActorKind::Owner {
            "memory.manage_content"
        } else {
            "memory.request_promotion"
        };
        let mut a = self.access(scope, fence, cap, true).await?;
        if scope.actor_kind != ActorKind::Owner {
            a.learning()?;
        }
        let mac = a.request_mac(&json!({"operation":"request_promotion","ids":ids,"ttl":ttl}))?;
        if let Some(v) = a.replay(key, &mac).await? {
            a.commit().await?;
            return Ok(v);
        }
        let (digest, snapshots) = a.batch(&ids).await?;
        let id = Uuid::new_v4();
        let credential = a.credential().await?;
        let expires = OffsetDateTime::now_utc() + time::Duration::seconds(ttl);
        sqlx::query("INSERT INTO memory_write_approvals(id,binding_id,actor_id,credential_id,grant_revision,candidate_ids,digest,fence,scope,state,payload,expires_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,'pending',$10,$11)")
            .bind(id).bind(scope.binding_id).bind(scope.actor_id).bind(credential).bind(scope.grant_revision).bind(&ids).bind(&digest).bind(serde_json::to_value(fence)?).bind(serde_json::to_value(scope)?).bind(snapshots).bind(expires).execute(&mut *a.tx).await?;
        a.advance().await?;
        let result=a.save_receipt(key,&mac,ids,json!({"request_id":id,"digest":digest,"state":"pending","revision":1,"expires_at":crate::memory::store::items::formatted(expires)})).await?;
        a.commit().await?;
        Ok(result)
    }
    pub async fn promotion_status(
        &self,
        scope: &Scope,
        fence: &Fence,
        id: Uuid,
    ) -> Result<Approval> {
        let cap = if scope.actor_kind == ActorKind::Owner {
            "memory.inspect"
        } else {
            "memory.promotion_status"
        };
        let mut a = self.access(scope, fence, cap, false).await?;
        let row = a.approval_row(id).await?;
        a.approval_actor(&row).await?;
        let expires: OffsetDateTime = row.try_get("expires_at")?;
        let mut state: String = row.try_get("state")?;
        if matches!(state.as_str(), "pending" | "approved") {
            if expires <= OffsetDateTime::now_utc() {
                state = "expired".into();
            } else if row.try_get::<Value, _>("fence")? != serde_json::to_value(fence)? {
                state = "stale".into();
            }
        }
        let ids: Vec<String> = row.try_get("candidate_ids")?;
        // Erased payloads never expose an old digest or an old snapshot.
        let digest = if row.try_get::<Option<Value>, _>("payload")?.is_some() {
            for id in &ids {
                a.candidate(id).await?;
            }
            row.try_get("digest")?
        } else {
            None
        };
        let result = Approval {
            id,
            state,
            revision: row.try_get("revision")?,
            digest,
            candidate_ids: ids,
            expires_at: crate::memory::store::items::formatted(expires),
        };
        a.commit().await?;
        Ok(result)
    }
    #[expect(
        clippy::too_many_arguments,
        reason = "Authenticated scope/fence and exact review parameters are separate authority inputs"
    )]
    pub async fn decide_promotion(
        &self,
        scope: &Scope,
        fence: &Fence,
        id: Uuid,
        key: &str,
        expected: i64,
        digest: &str,
        action: &str,
    ) -> Result<Value> {
        let mut a = self
            .access(scope, fence, "memory.manage_content", true)
            .await?;
        let mac=a.request_mac(&json!({"operation":"decide_promotion","id":id,"expected":expected,"digest":digest,"action":action}))?;
        if let Some(v) = a.replay(key, &mac).await? {
            a.commit().await?;
            return Ok(v);
        }
        let row = a.approval_row(id).await?;
        let state: String = row.try_get("state")?;
        if row.try_get::<i64, _>("revision")? != expected
            || row.try_get::<Option<String>, _>("digest")?.as_deref() != Some(digest)
        {
            return Err(Error::Conflict);
        }
        let next = match (state.as_str(), action) {
            ("pending", "approve") => "approved",
            ("pending", "reject") => "rejected",
            ("approved", "revoke") => "revoked",
            _ => return Err(Error::Conflict),
        };
        let ids: Vec<String> = row.try_get("candidate_ids")?;
        if action == "approve" {
            a.approval_live(&row).await?;
            let (current, _) = a.batch(&ids).await?;
            if current != digest {
                return Err(Error::Conflict);
            }
        }
        sqlx::query("UPDATE memory_write_approvals SET state=$2,reviewer_id=$3,revision=revision+1 WHERE id=$1")
            .bind(id).bind(next).bind(scope.actor_id).execute(&mut *a.tx).await?;
        a.advance().await?;
        let result = a
            .save_receipt(
                key,
                &mac,
                ids,
                json!({"request_id":id,"state":next,"revision":expected+1}),
            )
            .await?;
        a.commit().await?;
        Ok(result)
    }
    pub async fn execute_promotion(
        &self,
        scope: &Scope,
        fence: &Fence,
        id: Uuid,
        key: &str,
    ) -> Result<Value> {
        let cap = if scope.actor_kind == ActorKind::Owner {
            "memory.manage_content"
        } else {
            "memory.execute_promotion"
        };
        let mut a = self.access(scope, fence, cap, true).await?;
        if scope.actor_kind != ActorKind::Owner {
            a.learning()?;
        }
        let row = a.approval_row(id).await?;
        // Even an owner cannot borrow another credential's delegated batch.
        if row.try_get::<Uuid, _>("actor_id")? != scope.actor_id
            || row.try_get::<Uuid, _>("credential_id")? != a.credential().await?
        {
            return Err(Error::Denied);
        }
        a.approval_live(&row).await?;
        let state: String = row.try_get("state")?;
        if !matches!(state.as_str(), "approved" | "executed") {
            return Err(Error::Denied);
        }
        let mac = a.request_mac(&json!({"operation":"execute_promotion","id":id}))?;
        if let Some(v) = a.replay(key, &mac).await? {
            a.commit().await?;
            return Ok(v);
        }
        if state != "approved" {
            return Err(Error::Conflict);
        }
        let ids: Vec<String> = row.try_get("candidate_ids")?;
        let (digest, _) = a.batch(&ids).await?;
        if row.try_get::<Option<String>, _>("digest")?.as_deref() != Some(&digest) {
            return Err(Error::Conflict);
        }
        let mut results = vec![];
        for id in &ids {
            let c = a.candidate(id).await?;
            results.push(a.promote(&c, row.try_get("reviewer_id")?).await?);
        }
        // Any stale target, uniqueness collision or failed source insert above
        // rolls back every promotion, review and the execution receipt.
        sqlx::query(
            "UPDATE memory_write_approvals SET state='executed',revision=revision+1 WHERE id=$1",
        )
        .bind(id)
        .execute(&mut *a.tx)
        .await?;
        a.advance().await?;
        let result = a
            .save_receipt(
                key,
                &mac,
                ids,
                json!({"request_id":id,"state":"executed","results":results}),
            )
            .await?;
        a.commit().await?;
        Ok(result)
    }
}
impl Access {
    async fn approval_row(&mut self, id: Uuid) -> Result<sqlx::postgres::PgRow> {
        sqlx::query("SELECT * FROM memory_write_approvals WHERE id=$1 AND binding_id=$2 FOR UPDATE")
            .bind(id)
            .bind(self.scope.binding_id)
            .fetch_optional(&mut *self.tx)
            .await?
            .ok_or(Error::NotFound)
    }
    async fn approval_actor(&mut self, row: &sqlx::postgres::PgRow) -> Result<()> {
        if self.scope.actor_kind == ActorKind::Owner {
            return Ok(());
        }
        if row.try_get::<Uuid, _>("actor_id")? != self.scope.actor_id
            || row.try_get::<Uuid, _>("credential_id")? != self.credential().await?
        {
            return Err(Error::NotFound);
        }
        Ok(())
    }
    async fn approval_live(&mut self, row: &sqlx::postgres::PgRow) -> Result<()> {
        if row.try_get::<OffsetDateTime, _>("expires_at")? <= OffsetDateTime::now_utc() {
            return Err(Error::Expired);
        }
        if row.try_get::<Value, _>("fence")? != serde_json::to_value(&self.fence)? {
            return Err(Error::Conflict);
        }
        self.constrain_deadline(row.try_get("expires_at")?);
        let requester: Scope = serde_json::from_value(row.try_get("scope")?)?;
        if requester.binding_revision != self.scope.binding_revision
            || requester.authority_epoch != self.scope.authority_epoch
        {
            return Err(Error::Conflict);
        }
        let live:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_facade_grants WHERE binding_id=$1 AND actor_id=$2 AND credential_id=$3 AND revision=$4 AND revoked_at IS NULL AND expires_at>clock_timestamp() AND security_authority_current(security_generation))")
            .bind(self.scope.binding_id).bind(row.try_get::<Uuid,_>("actor_id")?).bind(row.try_get::<Uuid,_>("credential_id")?).bind(row.try_get::<i64,_>("grant_revision")?).fetch_one(&mut *self.tx).await?;
        if !live {
            return Err(Error::Denied);
        }
        Ok(())
    }
    async fn batch(&mut self, ids: &[String]) -> Result<(String, Value)> {
        let mut snapshots = vec![];
        for id in ids {
            let c: Candidate = self.candidate(id).await?;
            if !matches!(c.status.as_str(), "pending" | "deferred") {
                return Err(Error::Conflict);
            }
            self.candidate_admission(&c).await?;
            let target = if let Some(t) = &c.proposal.target {
                Some(self.current_target(t).await?)
            } else {
                None
            };
            snapshots.push(MemoryPromotionCandidateSnapshot::new(
                id,
                json!({"candidate":c,"target":target,"fence":self.fence}),
                c.proposal
                    .sources
                    .iter()
                    .map(serde_json::to_value)
                    .collect::<std::result::Result<Vec<_>, _>>()?,
                None,
            ));
        }
        let digest = memory_promotion_batch_digest(&snapshots).map_err(|_| Error::Invalid)?;
        Ok((digest, serde_json::to_value(snapshots)?))
    }
}
