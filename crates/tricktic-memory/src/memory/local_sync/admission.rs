use super::*;
use crate::memory::store::items::{Confirmation, Preview};
impl LocalSync {
    /// Path-only pre-read gate. A generation/epoch/heartbeat gap revokes whole-
    /// file eligibility. Even unchanged files then require explicit owner review.
    pub async fn admit(&self, s: &Scope, f: &Fence, p: PathRequest) -> Result<Value> {
        if !valid_path(&p.path) {
            return Err(Error::Invalid);
        }
        let owner = s.actor_kind == ActorKind::Owner;
        if p.review && !owner {
            return Err(Error::Denied);
        }
        let mut a = self
            .store
            .access(
                s,
                f,
                if p.review {
                    "memory.manage_content"
                } else {
                    capability(s)
                },
                false,
            )
            .await?;
        let r = root(&mut a, p.root_id, owner).await?;
        let directory: String = r.try_get("directory")?;
        let path = std::path::Path::new(&p.path);
        if path.parent() != Some(std::path::Path::new(&directory))
            || path
                .file_name()
                .is_none_or(|v| v.eq_ignore_ascii_case("MEMORY.md"))
            || path
                .extension()
                .is_none_or(|v| !v.eq_ignore_ascii_case("md"))
            || excluded(&mut a, &r, &p.path).await?
        {
            return Err(Error::Denied);
        }
        let current = serde_json::to_value(f)?;
        // A host root has no continuous observer: the hook runs per edit. Its
        // continuity is the unchanged fence since its last admission (any
        // policy change clears that fence), not a 60-second heartbeat.
        let binding_wide: bool = r.try_get("binding_wide")?;
        let live:bool=sqlx::query_scalar("SELECT coalesce(fence=$2 AND ($3 OR last_seen>clock_timestamp()-interval '60 seconds'),$3 AND last_seen IS NULL) FROM memory_local_roots WHERE id=$1")
            .bind(p.root_id).bind(&current).bind(binding_wide).fetch_one(&mut *a.tx).await?;
        if !live {
            sqlx::query("UPDATE memory_local_sources SET requires_review=true WHERE root_id=$1")
                .bind(p.root_id)
                .execute(&mut *a.tx)
                .await?;
            sqlx::query("UPDATE memory_local_admissions SET revoked=true WHERE source_id IN (SELECT id FROM memory_local_sources WHERE root_id=$1)").bind(p.root_id).execute(&mut *a.tx).await?;
        }
        sqlx::query(
            "UPDATE memory_local_roots SET fence=$2,last_seen=clock_timestamp() WHERE id=$1",
        )
        .bind(p.root_id)
        .bind(&current)
        .execute(&mut *a.tx)
        .await?;
        let o: Observation = serde_json::from_value(r.try_get("observation")?)?;
        let digest = mac(
            a.secret,
            &serde_json::to_vec(&(o.repository_id, o.workspace_id, &p.path))?,
        )?;
        let lineage = identity(a.secret, digest.as_bytes())?;
        let incarnation = identity(a.secret, &serde_json::to_vec(&(lineage, o.workspace_id))?)?;
        let erased:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE tenant_id=$1 AND (lineage_id=$2 OR source_incarnation=$3))")
            .bind(s.tenant_id).bind(lineage).bind(incarnation).fetch_one(&mut *a.tx).await?;
        if erased {
            return Err(Error::Denied);
        }
        // The owner's authorization of the host covers a new file in a live
        // host root; an ADE source always starts with review.
        let source:Uuid=sqlx::query_scalar("INSERT INTO memory_local_sources(id,tenant_id,binding_id,root_id,source_mac,lineage,incarnation,path,policy_epochs,deletion_watermark,requires_review) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) ON CONFLICT(binding_id,source_mac) DO UPDATE SET source_mac=EXCLUDED.source_mac RETURNING id")
            .bind(Uuid::new_v4()).bind(s.tenant_id).bind(s.binding_id).bind(p.root_id).bind(digest).bind(lineage).bind(incarnation).bind(&p.path).bind(&f.policy_epochs).bind(f.deletion_watermark).bind(!(binding_wide && live)).fetch_one(&mut *a.tx).await?;
        let row = sqlx::query("SELECT * FROM memory_local_sources WHERE id=$1 FOR UPDATE")
            .bind(source)
            .fetch_one(&mut *a.tx)
            .await?;
        if row.try_get::<bool, _>("erased")? || row.try_get::<Uuid, _>("root_id")? != p.root_id {
            return Err(Error::Denied);
        }
        let eligible = f.mode == memory_protocol::memory::Mode::Learn && !f.paused && !s.read_only;
        let disposition = if !eligible {
            "policy_denied"
        } else if row.try_get::<bool, _>("requires_review")? && !p.review {
            "review_required"
        } else {
            "admitted"
        };
        let admission = if disposition == "admitted" {
            let id = Uuid::new_v4();
            sqlx::query("INSERT INTO memory_local_admissions(id,source_id,actor_id,fence,observation,reviewed) VALUES($1,$2,$3,$4,$5,$6)")
                .bind(id).bind(source).bind(s.actor_id).bind(&current).bind(serde_json::to_value(o)?).bind(p.review).execute(&mut *a.tx).await?;
            Some(id)
        } else {
            None
        };
        a.commit().await?;
        Ok(
            json!({"version":VERSION,"source_id":source,"admission_id":admission,"disposition":disposition,"user_opt_in":row.try_get::<bool,_>("user_opt_in")?,"policy_epochs":f.policy_epochs,"deletion_watermark":f.deletion_watermark}),
        )
    }
    pub async fn paths(&self, s: &Scope, f: &Fence, id: Uuid) -> Result<Value> {
        let owner = s.actor_kind == ActorKind::Owner;
        let mut a = self
            .store
            .access(
                s,
                f,
                if owner {
                    "memory.manage_content"
                } else {
                    INGRESS_CAPABILITY
                },
                false,
            )
            .await?;
        root(&mut a, id, owner).await?;
        let paths:Vec<String>=sqlx::query_scalar("SELECT path FROM memory_local_sources WHERE root_id=$1 AND NOT erased AND path IS NOT NULL ORDER BY path LIMIT 1025")
            .bind(id).fetch_all(&mut *a.tx).await?;
        if paths.len() > 1024 {
            return Err(Error::Incomplete);
        }
        a.commit().await?;
        Ok(json!({"paths":paths}))
    }
    pub async fn preview(&self, s: &Scope, f: &Fence, input: Input) -> Result<Preview> {
        if s.actor_kind != ActorKind::Owner {
            return Err(Error::Denied);
        }
        let mut a = self
            .store
            .access(s, f, "memory.manage_content", false)
            .await?;
        let source = self.check(&mut a, &input, true).await?;
        let impact = self.impact(&mut a, &source, &input).await?;
        let p = a.preview("local_resync", impact).await?;
        a.commit().await?;
        Ok(p)
    }
    pub(super) async fn confirm_resync(
        &self,
        a: &mut Access,
        input: &Input,
        c: &Confirmation,
        source: &sqlx::postgres::PgRow,
    ) -> Result<()> {
        let impact = self.impact(a, source, input).await?;
        a.confirm("local_resync", c, &impact).await
    }
    async fn impact(
        &self,
        a: &mut Access,
        source: &sqlx::postgres::PgRow,
        input: &Input,
    ) -> Result<Value> {
        Ok(
            json!({"source_id":source.try_get::<Uuid,_>("id")?,"source_revision":source.try_get::<i64,_>("revision")?,
            "input_mac":mac(a.secret,&serde_json::to_vec(input)?)?,"disposition":self.disposition(a,source,input).await?,
            "effect":"review_current_whole_file_and_preserve_denied_interval"}),
        )
    }
}
