use super::*;
use memory_protocol::memory::jobs::{Purpose, Submission, VERSION};
impl References {
    pub(crate) async fn prior_refresh(
        &self,
        s: &Scope,
        f: &Fence,
        key: Uuid,
        revision: i64,
        worker: &jobs::Worker,
    ) -> Result<Option<Value>> {
        let mut a = self
            .store
            .access(s, f, "memory.manage_content", true)
            .await?;
        if f.mode != Mode::Learn || f.paused {
            return Err(Error::Denied);
        }
        let prior:Option<(Uuid,Option<Value>)>=sqlx::query_as("SELECT id,reference FROM memory_jobs WHERE binding_id=$1 AND actor_id=$2 AND request_key=$3 AND kind='memory.reference_refresh'")
            .bind(s.binding_id).bind(s.actor_id).bind(key).fetch_optional(&mut *a.tx).await?;
        if let Some((id, reference)) = prior {
            if reference
                .as_ref()
                .is_some_and(|v| v["sources"][0]["revision"] != json!(revision))
            {
                return Err(Error::Conflict);
            }
            a.commit().await?;
            let receipt = worker
                .status(s, f, id)
                .await
                .map_err(|_| Error::Unavailable)?;
            return Ok(Some(
                json!({"receipt_id":id,"job":receipt,"state":receipt.state}),
            ));
        }
        a.commit().await?;
        Ok(None)
    }
    /// Server-held adapter registration only; never expose checkout config in HTTP.
    /// Identity changes require a new source incarnation, never path/branch retargeting.
    pub async fn register(&self, s: &Scope, f: &Fence, identity: Identity) -> Result<SourceRef> {
        identity.validate()?;
        if s.repository_id != Some(identity.repository_id) {
            return Err(Error::Denied);
        }
        let mut a = self
            .store
            .access(s, f, "memory.manage_content", true)
            .await?;
        let existing=sqlx::query("SELECT * FROM memory_reference_sources WHERE binding_id=$1 AND repository_id=$2 FOR UPDATE")
            .bind(s.binding_id).bind(identity.repository_id).fetch_optional(&mut *a.tx).await?;
        let row = if let Some(row) = existing {
            if row.try_get::<Value, _>("identity")? != json!(identity) {
                return Err(Error::Conflict);
            }
            row
        } else {
            sqlx::query("INSERT INTO memory_reference_sources(id,tenant_id,binding_id,repository_id,identity,incarnation,lineage) VALUES($1,$2,$3,$4,$5,$6,$7) RETURNING *")
                .bind(Uuid::new_v4()).bind(s.tenant_id).bind(s.binding_id).bind(identity.repository_id).bind(json!(identity)).bind(Uuid::new_v4()).bind(Uuid::new_v4()).fetch_one(&mut *a.tx).await?
        };
        let source = admission::source(&row)?;
        a.advance().await?;
        a.commit().await?;
        Ok(source)
    }
    pub async fn observe(
        &self,
        s: &Scope,
        f: &Fence,
        p: &dyn crate::memory::ports::Repository,
    ) -> Result<Commits> {
        let mut a = self
            .store
            .access(s, f, "memory.manage_content", true)
            .await?;
        if f.mode != Mode::Learn || f.paused {
            return Err(Error::Denied);
        }
        let row=sqlx::query("SELECT * FROM memory_reference_sources WHERE binding_id=$1 AND repository_id=$2 FOR UPDATE")
            .bind(s.binding_id).bind(s.repository_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::Unavailable)?;
        let source = admission::source(&row)?;
        let r = Reference {
            scope: s.clone(),
            fence: f.clone(),
            egress_revision: 0,
            workspace_id: None,
            observation_id: None,
            purpose: Purpose::Learning,
            sources: vec![source.clone()],
        };
        admission::admit(&mut a.tx, &r, &source).await?;
        let identity: Identity = serde_json::from_value(row.try_get("identity")?)?;
        let permit = crate::memory::ports::Permit {
            reference: &r,
            effect_id: Uuid::new_v4(),
            internal: true,
        };
        let observation = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            p.observe(&permit, &identity),
        )
        .await;
        let commits = match observation {
            Ok(Ok(commits)) => commits,
            _ => {
                sqlx::query("UPDATE memory_reference_sources SET observed_available=false,observed_at=clock_timestamp() WHERE id=$1")
                .bind(row.try_get::<Uuid,_>("id")?).execute(&mut *a.tx).await?;
                a.commit().await?;
                return Err(Error::Unavailable);
            }
        };
        if !valid_commit(&commits.main)
            || commits.board.as_deref().is_some_and(|v| !valid_commit(v))
        {
            return Err(Error::Invalid);
        }
        sqlx::query("UPDATE memory_reference_sources SET observed=$2,observed_at=clock_timestamp(),observed_available=true WHERE id=$1")
            .bind(row.try_get::<Uuid, _>("id")?)
            .bind(json!(commits))
            .execute(&mut *a.tx)
            .await?;
        a.commit().await?;
        Ok(commits)
    }
    /// Exclusion revision fences every in-flight worker and prior snapshot read.
    pub async fn exclusions(
        &self,
        s: &Scope,
        f: &Fence,
        revision: i64,
        paths: Vec<String>,
        excluded: bool,
    ) -> Result<()> {
        if paths.len() > 1000 || paths.iter().any(|p| !valid_path(p)) {
            return Err(Error::Invalid);
        }
        let mut a = self
            .store
            .access(s, f, "memory.manage_content", true)
            .await?;
        let changed=sqlx::query("UPDATE memory_reference_sources SET excluded_paths=$4,excluded=$5,revision=revision+1 WHERE binding_id=$1 AND repository_id=$2 AND revision=$3")
            .bind(s.binding_id).bind(s.repository_id).bind(revision).bind(paths).bind(excluded).execute(&mut *a.tx).await?;
        if changed.rows_affected() != 1 {
            return Err(Error::Conflict);
        }
        a.advance().await?;
        a.commit().await
    }
    pub async fn refresh(
        &self,
        s: &Scope,
        f: &Fence,
        key: Uuid,
        revision: i64,
        worker: &jobs::Worker,
    ) -> Result<Value> {
        let mut a = self
            .store
            .access(s, f, "memory.manage_content", true)
            .await?;
        if f.mode != Mode::Learn || f.paused {
            return Err(Error::Denied);
        }
        let row=sqlx::query("SELECT * FROM memory_reference_sources WHERE binding_id=$1 AND repository_id=$2 FOR SHARE")
            .bind(s.binding_id).bind(s.repository_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::Unavailable)?;
        let source = admission::source(&row)?;
        if source.revision != revision {
            return Err(Error::Conflict);
        }
        if !row.try_get::<bool, _>("observed_available")? {
            return Err(Error::Unavailable);
        }
        let commits: Commits = serde_json::from_value(
            row.try_get::<Option<Value>, _>("observed")?
                .ok_or(Error::Unavailable)?,
        )?;
        let r = Reference {
            scope: s.clone(),
            fence: f.clone(),
            egress_revision: 0,
            workspace_id: None,
            observation_id: None,
            purpose: Purpose::Learning,
            sources: vec![source.clone()],
        };
        admission::admit(&mut a.tx, &r, &source).await?;
        let payload = json!({"identity":row.try_get::<Value,_>("identity")?,"commits":commits,"excluded_paths":row.try_get::<Vec<String>,_>("excluded_paths")?});
        a.commit().await?;
        let receipt = worker
            .submit(Submission {
                version: VERSION,
                kind: "memory.reference_refresh".into(),
                idempotency_key: key,
                reference: r,
                payload,
            })
            .await
            .map_err(|e| match e {
                jobs::Error::Denied => Error::Denied,
                jobs::Error::Conflict => Error::Conflict,
                _ => Error::Unavailable,
            })?;
        Ok(json!({"receipt_id":receipt.id,"job":receipt,"state":"queued"}))
    }
}
