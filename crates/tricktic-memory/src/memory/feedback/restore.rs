use super::*;
use crate::memory::{
    domain::{self, Version},
    store::items::formatted,
};
use time::OffsetDateTime;

impl Feedback {
    /// Owner reversal of the judged-misses policy only. Immutable successors
    /// retain both archive and reversal history; erasure is never reversible.
    pub async fn restore_archive(
        &self,
        s: &Scope,
        f: &Fence,
        id: &str,
        revision: i64,
        key: &str,
    ) -> Result<Value> {
        if s.actor_kind != ActorKind::Owner {
            return Err(Error::Denied);
        }
        let mut a = self
            .store
            .access(s, f, "memory.manage_content", true)
            .await?;
        if f.paused || a.effective_mode() == Mode::Off {
            return Err(Error::Denied);
        }
        let mac = a.request_mac(
            &json!({"operation":"reverse_judged_archive","id":id,"revision":revision}),
        )?;
        if let Some(value) = a.replay_effect(key, &mac).await? {
            a.commit().await?;
            return Ok(value);
        }
        let row = a.stored(id).await?;
        if row.revision != revision || row.recorded_until.is_some() {
            return Err(Error::Conflict);
        }
        let version = a.hydrate(row).await?;
        let before = &version.record;
        if before.status != "archived"
            || before.metadata["evidence_archive"]["policy"] != "judged_misses.v1"
        {
            return Err(Error::Denied);
        }
        let mut after = before.clone();
        let now = OffsetDateTime::now_utc()
            .max(domain::timestamp(&before.recorded_from)? + time::Duration::microseconds(1));
        let now = now
            .replace_nanosecond(now.nanosecond() / 1000 * 1000)
            .map_err(|_| Error::Invalid)?;
        after.id = format!("mem_{}", Uuid::new_v4());
        after.revision += 1;
        after.predecessor_id = Some(id.into());
        after.status = "active".into();
        after.recorded_from = formatted(now);
        after.created_at = after.recorded_from.clone();
        after
            .extensions
            .insert("last_used_at".into(), json!(after.recorded_from));
        after
            .metadata
            .as_object_mut()
            .ok_or(Error::Invalid)?
            .remove("evidence_archive");
        domain::policy::validate_edit(before, &after)?;
        sqlx::query("UPDATE memory_item_versions SET recorded_until=$3,successor_id=$4,is_latest=false WHERE tenant_id=$1 AND id=$2 AND is_latest")
            .bind(s.tenant_id).bind(id).bind(now).bind(&after.id).execute(&mut *a.tx).await?;
        a.insert(&Version {
            record: after.clone(),
            sources: version.sources,
            recorded_until: None,
            successor_id: None,
        })
        .await?;
        sqlx::query("INSERT INTO memory_maintenance_evidence(id,binding_id,item_id,item_revision,action,evidence) VALUES(gen_random_uuid(),$1,$2,$3,'owner_archive_reversal',$4)")
            .bind(s.binding_id).bind(&after.id).bind(after.revision).bind(json!({"predecessor_id":id,"actor_id":s.actor_id})).execute(&mut *a.tx).await?;
        a.advance().await?;
        let value = a
            .save_effect(
                key,
                &mac,
                vec![id.into(), after.id.clone()],
                json!({"item_id":after.id,"revision":after.revision,"status":"active"}),
            )
            .await?;
        a.commit().await?;
        Ok(value)
    }
}
