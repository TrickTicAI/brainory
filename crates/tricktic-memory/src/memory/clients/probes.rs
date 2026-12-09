//! Explicit setup traffic. The canary traverses actual admission, promotion and
//! SQL retrieval inside one transaction that ALWAYS rolls back. No normal
//! reader, worker, quality observer or restored database can see the canary.
//! A durable content-free receipt survives interruption; retry repeats the
//! transaction, whose cleanup is guaranteed by PostgreSQL on connection loss.
use super::*;
use crate::memory::{
    candidates::{Candidate, Proposal},
    domain::Applicability,
    retrieval::Retrieval,
};
use memory_protocol::memory::{retrieval::Recall, Mode};

impl Fleet {
    pub async fn verify(
        &self,
        s: &Scope,
        f: &Fence,
        host: Uuid,
        revision: i64,
        key: &str,
    ) -> Result<Value> {
        if key.is_empty() || key.len() > 128 {
            return Err(Error::Invalid);
        }
        let mut a = self
            .store
            .access(s, f, "memory.manage_clients", true)
            .await?;
        let row=sqlx::query("SELECT c.id,c.revision,c.online,c.revoked,c.report,c.credential_id,EXISTS(SELECT 1 FROM memory_facade_grants g WHERE g.id=c.credential_id AND g.revoked_at IS NULL AND g.expires_at>clock_timestamp() AND security_authority_current(g.security_generation)) AS credential_live FROM memory_clients c WHERE binding_id=$1 AND host_id=$2 AND NOT erased")
            .bind(s.binding_id).bind(host).fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?;
        let client: Uuid = row.try_get("id")?;
        if !row.try_get::<bool, _>("credential_live")? || row.try_get::<bool, _>("revoked")? {
            return Err(Error::Denied);
        }
        if row.try_get::<i64, _>("revision")? != revision {
            return Err(Error::Conflict);
        }
        let prior:Option<(Uuid,Uuid,i64,Value,Option<Value>,bool)>=sqlx::query_as("SELECT id,client_id,client_revision,fence,result,expires_at>clock_timestamp() FROM memory_client_probes WHERE binding_id=$1 AND actor_id=$2 AND request_key=$3")
            .bind(s.binding_id).bind(s.actor_id).bind(key).fetch_optional(&mut *a.tx).await?;
        let id = if let Some((id, c, v, p, result, live)) = prior {
            if c != client || v != revision || p != serde_json::to_value(f)? || !live {
                return Err(Error::Conflict);
            }
            if let Some(result) = result {
                a.commit().await?;
                return Ok(result);
            }
            id
        } else {
            let id = Uuid::new_v4();
            sqlx::query("INSERT INTO memory_client_probes(id,binding_id,actor_id,client_id,request_key,client_revision,fence) VALUES($1,$2,$3,$4,$5,$6,$7)")
                .bind(id).bind(s.binding_id).bind(s.actor_id).bind(client).bind(key).bind(revision).bind(serde_json::to_value(f)?).execute(&mut *a.tx).await?;
            id
        };
        let report: Report = serde_json::from_value(
            row.try_get::<Option<Value>, _>("report")?
                .ok_or(Error::Unavailable)?,
        )?;
        if !row.try_get::<bool, _>("credential_live")?
            || report.credential_id != row.try_get::<Option<Uuid>, _>("credential_id")?
            || !row.try_get::<bool, _>("online")?
            || row.try_get::<bool, _>("revoked")?
            || !report.fresh(OffsetDateTime::now_utc().unix_timestamp())
            || report.version != VERSION
            || report.policy.as_ref() != Some(f)
            || report.bundle_revision.as_deref() != Some(super::reports::bundle_revision())
            || report
                .components
                .get("credential")
                .is_none_or(|c| c.working != Some(true))
        {
            return Err(Error::Unavailable);
        }
        a.commit().await?;
        // Bounded operation; cancellation drops the transaction and canary.
        let result = tokio::time::timeout(std::time::Duration::from_secs(5), self.canary(s, f, id))
            .await
            .map_err(|_| Error::Expired)??;
        let result = json!({"id":id,"purpose":"setup","status":result,"cleanup_complete":true,
            "client_revision":revision,"expires_in_seconds":900,"provider_verification":"not_checked",
            "path":"client_connection_and_owned_storage","learning_and_quality":"excluded"});
        let mut a = self
            .store
            .access(s, f, "memory.manage_clients", true)
            .await?;
        let changed=sqlx::query("UPDATE memory_client_probes p SET status='complete',result=$2 FROM memory_clients c WHERE p.id=$1 AND c.id=p.client_id AND c.revision=p.client_revision AND NOT c.revoked AND p.expires_at>clock_timestamp()")
            .bind(id).bind(&result).execute(&mut *a.tx).await?.rows_affected();
        if changed != 1 {
            return Err(Error::Conflict);
        }
        a.commit().await?;
        Ok(result)
    }

    pub(super) async fn canary(&self, s: &Scope, f: &Fence, id: Uuid) -> Result<&'static str> {
        if f.mode == Mode::Off {
            return Ok("configured_off");
        }
        let retrieval = Retrieval {
            store: self.store.clone(),
            provider: None,
        };
        let mut a = self.store.access(s, f, "recall", false).await?;
        let query = format!("memorysetup{}", id.simple());
        let q = Recall {
            query: query.clone(),
            ..Default::default()
        };
        if f.mode == Mode::ReadOnly || f.paused || s.read_only {
            // Actual authorized recall SQL, no corpus content in the receipt.
            retrieval.candidates(&mut a, &q, None).await?;
            a.tx.rollback().await?;
            return Ok("recall_verified_write_skipped_by_policy");
        }
        a.learning()?;
        if !s.capabilities.iter().any(|c| c == "remember")
            || !s.capabilities.iter().any(|c| c == "memory.manage_content")
        {
            return Err(Error::Denied);
        }
        let applicability = Applicability::Project {
            repository_id: s.repository_id.ok_or(Error::Denied)?,
        };
        let record = crate::memory::candidates::tools::tool_record(
            s,
            f,
            &json!({"scope":{"type":s.scope_type,"id":s.upstream_project_id},
            "kind":"note","content":query,"title":query,"tags":["setup"],"metadata":{"purpose":"setup","quality_eligible":false}}),
            applicability,
        )?;
        let mut proposal = Proposal {
            record,
            sources: vec![],
            target: None,
            admission_id: None,
            forget: false,
        };
        a.admit(&mut proposal).await?;
        let c = Candidate {
            id: format!("memcand_{}", Uuid::new_v4()),
            revision: 1,
            status: "pending".into(),
            proposal,
            owner_required: true,
            result_id: None,
        };
        let credential = a.credential().await?;
        sqlx::query("INSERT INTO memory_write_candidates(id,tenant_id,binding_id,actor_id,credential_id,sensitivity,lineages,source_incarnations,payload) VALUES($1,$2,$3,$4,$5,'normal',$6,ARRAY[]::uuid[],$7)")
            .bind(&c.id).bind(s.tenant_id).bind(s.binding_id).bind(s.actor_id).bind(credential)
            .bind(vec![c.proposal.record.lineage_id]).bind(serde_json::to_value(&c)?).execute(&mut *a.tx).await?;
        let accepted = a.promote(&c, Some(s.actor_id)).await?;
        let items = retrieval.candidates(&mut a, &q, None).await?;
        let verified = items.iter().any(|(r, _)| {
            Some(r.id.as_str()) == accepted["memory_item_id"].as_str() && r.content == query
        });
        // No commit path exists, including after successful verification.
        a.tx.rollback().await?;
        if !verified {
            return Err(Error::Unavailable);
        }
        Ok("remember_accept_recall_cleanup_verified")
    }
}
