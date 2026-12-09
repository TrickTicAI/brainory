//! Owner policy and authenticated enrolled-source negotiation. No ADE wire change.
use super::*;
use crate::memory::store::items::Access;
use memory_protocol::memory::{context::ComposeRequest, ActorKind};
use serde::{Deserialize, Serialize};

pub const VERSION: &str = "memory.client-recall-policy/v1";

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Configuration {
    pub standing_enabled: bool,
    pub composition_enabled: bool,
    pub host_id: Uuid,
    pub max_bytes: u32,
    pub max_tokens: u32,
}

async fn view(a: &mut Access) -> Result<Value> {
    let row = sqlx::query("SELECT standing_brief_enabled,standing_brief_revision,recall_composition_policy FROM memory_item_store_state WHERE binding_id=$1")
        .bind(a.scope.binding_id).fetch_one(&mut *a.tx).await?;
    Ok(json!({"version":VERSION,"binding_id":a.scope.binding_id,
        "revision":row.try_get::<i64,_>("standing_brief_revision")?,
        "standing_enabled":row.try_get::<bool,_>("standing_brief_enabled")?,
        "configuration":row.try_get::<Option<Value>,_>("recall_composition_policy")?}))
}

impl Fleet {
    pub async fn recall_policy(&self, s: &Scope, f: &Fence) -> Result<Value> {
        if s.actor_kind != ActorKind::Owner || s.scope_type != "project" {
            return Err(Error::Denied);
        }
        let mut a = self
            .store
            .access(s, f, "memory.manage_clients", false)
            .await?;
        let result = view(&mut a).await?;
        a.commit().await?;
        Ok(result)
    }

    pub async fn configure_recall_policy(
        &self,
        s: &Scope,
        f: &Fence,
        revision: i64,
        key: &str,
        config: Configuration,
    ) -> Result<Value> {
        if s.actor_kind != ActorKind::Owner || s.scope_type != "project" {
            return Err(Error::Denied);
        }
        if revision < 1
            || !(512..=8000).contains(&config.max_bytes)
            || !(512..=8000).contains(&config.max_tokens)
        {
            return Err(Error::Invalid);
        }
        let mut a = self
            .store
            .access(s, f, "memory.manage_clients", true)
            .await?;
        let digest = a.request_mac(&json!({"operation":"configure_recall_policy","revision":revision,"configuration":config}))?;
        if let Some(saved) = a.replay_effect(key, &digest).await? {
            a.commit().await?;
            return Ok(saved);
        }
        // Revocation must not strand a serving switch: the owner can still
        // disable a policy for that binding's formerly enrolled host.
        let enrolled: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_clients WHERE binding_id=$1 AND host_id=$2 AND ((NOT revoked AND NOT erased) OR $3))")
            .bind(s.binding_id).bind(config.host_id)
            .bind(!config.standing_enabled && !config.composition_enabled)
            .fetch_one(&mut *a.tx).await?;
        if !enrolled {
            return Err(Error::NotFound);
        }
        let next = revision.checked_add(1).ok_or(Error::Invalid)?;
        let changed = sqlx::query("UPDATE memory_item_store_state SET standing_brief_enabled=$2,standing_brief_revision=$3,recall_composition_policy=$4 WHERE binding_id=$1 AND standing_brief_revision=$5")
            .bind(s.binding_id).bind(config.standing_enabled).bind(next)
            .bind(serde_json::to_value(&config)?).bind(revision).execute(&mut *a.tx).await?.rows_affected();
        if changed != 1 {
            return Err(Error::Conflict);
        }
        let result = view(&mut a).await?;
        let result = a.save_effect(key, &digest, vec![], result).await?;
        a.commit().await?;
        Ok(result)
    }

    pub async fn source_recall_policy(&self, s: &Scope, f: &Fence, source: Uuid) -> Result<Value> {
        let mut a = self.store.access(s, f, "recall", false).await?;
        let result = source_policy(&mut a, source).await?;
        a.commit().await?;
        Ok(result)
    }
}

pub(in crate::memory) async fn source_policy(a: &mut Access, source: Uuid) -> Result<Value> {
    // A source is not a self-asserted host/profile selector. Require its owner,
    // repository, live enrollment and unchanged erasure/source restrictions.
    let row = sqlx::query("SELECT x.host_id,x.session_id,x.observation FROM memory_capture_sources x JOIN memory_clients c ON c.binding_id=x.binding_id AND c.host_id=x.host_id WHERE x.id=$1 AND x.binding_id=$2 AND x.actor_id=$3 AND x.repository_id=$4 AND x.client_version=1 AND NOT x.excluded AND NOT x.internal AND NOT x.erased AND NOT c.revoked AND NOT c.erased AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences e WHERE e.tenant_id=$5 AND (e.lineage_id=x.lineage OR e.source_incarnation=x.incarnation)) FOR SHARE OF x,c")
        .bind(source).bind(a.scope.binding_id).bind(a.scope.actor_id)
        .bind(a.scope.repository_id).bind(a.scope.tenant_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?;
    let mut result = view(a).await?;
    let config: Option<Configuration> = serde_json::from_value(result["configuration"].clone())?;
    let host: Uuid = row.try_get("host_id")?;
    let enabled = config
        .as_ref()
        .is_some_and(|c| c.composition_enabled && c.host_id == host);
    result["configured"] = json!(config.is_some());
    result["source_id"] = json!(source);
    result["session_id"] = json!(row.try_get::<Uuid, _>("session_id")?);
    result["observation_id"] = row.try_get::<Value, _>("observation")?["id"].clone();
    result["recall_composition"] = json!({"mode":if enabled {"enabled"} else {"off"},
        "repository":a.scope.upstream_project_id,
        "max_bytes":config.as_ref().map_or(8000,|c| c.max_bytes),
        "max_tokens":config.as_ref().map_or(8000,|c| c.max_tokens)});
    result.as_object_mut().unwrap().remove("configuration");
    Ok(result)
}

pub(in crate::memory) async fn authorize_composition(
    a: &mut Access,
    q: &ComposeRequest,
) -> Result<()> {
    let Some(composition) = &q.recall_composition else {
        return Ok(());
    };
    let Some(revision) = composition.policy_revision else {
        // Preserve old local opt-in only until the owner sets authoritative
        // policy. Omitting negotiation must not bypass an explicit rollback.
        if !view(a).await?["configuration"].is_null() {
            return Err(Error::Conflict);
        }
        return Ok(());
    };
    let policy = source_policy(a, q.source_id.ok_or(Error::Invalid)?).await?;
    if policy["revision"] != revision
        || policy["recall_composition"]["mode"] != "enabled"
        || policy["session_id"] != json!(q.session_id)
        || policy["observation_id"] != json!(q.observation_id)
        || composition.max_bytes
            > policy["recall_composition"]["max_bytes"]
                .as_u64()
                .ok_or(Error::Invalid)? as usize
        || q.max_tokens
            > policy["recall_composition"]["max_tokens"]
                .as_u64()
                .ok_or(Error::Invalid)? as u32
    {
        return Err(Error::Conflict);
    }
    Ok(())
}
