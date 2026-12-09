//! EX-185: the owner's switch for the task-start chooser, on the account's
//! own (global) memory. `GET /task-start-chooser` shows it; `PUT
//! /task-start-chooser` with the current revision (0 before the first save)
//! turns it on or off for every project of the account. No row means off.
use super::*;
use crate::memory::store::items::Access;

pub const VERSION: &str = "memory.task-start-chooser/v1";

pub(super) fn handles(path: &str) -> bool {
    path.ends_with("/task-start-chooser")
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Input {
    enabled: bool,
}

fn owner_global(s: &Scope) -> Result<(), Error> {
    if s.actor_kind != ActorKind::Owner || s.scope_type != "global_user" {
        return Err(Error::Denied);
    }
    Ok(())
}

async fn view(a: &mut Access) -> Result<Value, Error> {
    let row: Option<(bool, i64)> = sqlx::query_as(
        "SELECT enabled,revision FROM memory_task_start_chooser_settings WHERE binding_id=$1",
    )
    .bind(a.scope.binding_id)
    .fetch_optional(&mut *a.tx)
    .await?;
    let (enabled, revision) = row.unwrap_or((false, 0));
    Ok(
        json!({"version":VERSION,"enabled":enabled,"revision":revision,
        "rule":crate::memory::retrieval::chooser::RULE,
        "offered":crate::memory::retrieval::chooser::OFFERED,
        "max_items":crate::memory::retrieval::automatic::MAX_ITEMS}),
    )
}

impl Authority {
    async fn chooser_access(&self, s: &Scope, f: &Fence, write: bool) -> Result<Access, Error> {
        owner_global(s)?;
        self.store
            .access(s, f, "memory.manage_content", write)
            .await
    }

    pub(super) async fn task_start_chooser(&self, s: &Scope, f: &Fence) -> Result<Value, Error> {
        let mut a = self.chooser_access(s, f, false).await?;
        let result = view(&mut a).await?;
        a.commit().await?;
        Ok(result)
    }

    pub(super) async fn configure_task_start_chooser(
        &self,
        s: &Scope,
        f: &Fence,
        revision: i64,
        key: &str,
        input: Input,
    ) -> Result<Value, Error> {
        if revision < 0 {
            return Err(Error::Invalid);
        }
        let mut a = self.chooser_access(s, f, true).await?;
        let digest = a.request_mac(&json!({"operation":"configure_task_start_chooser",
            "revision":revision,"enabled":input.enabled}))?;
        if let Some(saved) = a.replay_effect(key, &digest).await? {
            a.commit().await?;
            return Ok(saved);
        }
        let changed = if revision == 0 {
            sqlx::query("INSERT INTO memory_task_start_chooser_settings(binding_id,enabled) VALUES($1,$2) ON CONFLICT DO NOTHING")
                .bind(s.binding_id).bind(input.enabled)
                .execute(&mut *a.tx).await?.rows_affected()
        } else {
            sqlx::query("UPDATE memory_task_start_chooser_settings SET enabled=$2,revision=revision+1,updated_at=clock_timestamp() WHERE binding_id=$1 AND revision=$3")
                .bind(s.binding_id).bind(input.enabled).bind(revision)
                .execute(&mut *a.tx).await?.rows_affected()
        };
        if changed != 1 {
            return Err(Error::Conflict);
        }
        let result = view(&mut a).await?;
        let result = a.save_effect(key, &digest, vec![], result).await?;
        a.commit().await?;
        Ok(result)
    }
}

pub(super) async fn dispatch(a: &Authority, r: &Dispatch) -> Result<Value, Error> {
    let key = r.idempotency_key.as_deref().unwrap_or("");
    match r.method.as_str() {
        "GET" => a.task_start_chooser(&r.scope, &r.fence).await,
        "PUT" => {
            let revision = r
                .expected_revision
                .as_deref()
                .and_then(|v| v.trim_matches('"').parse().ok())
                .ok_or(Error::Invalid)?;
            let input = serde_json::from_value(r.body.clone()).map_err(|_| Error::Invalid)?;
            a.configure_task_start_chooser(&r.scope, &r.fence, revision, key, input)
                .await
        }
        _ => Err(Error::Unavailable),
    }
}
