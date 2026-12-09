//! Version-bound operational evidence. Resolution is read-only structured I/O.
mod create;
mod pointers;
pub use create::NewDefinition;
mod procedures;
#[cfg(test)]
mod tests;
use crate::memory::{
    domain::{self, Applicability, Record, Version},
    store::items::{formatted, Access, Error, ItemStore, Result},
};
use memory_protocol::{
    memory::{Fence, Scope},
    Uuid,
};
pub use pointers::{Host, ObservationResult, Pointer, Target};
pub use procedures::Procedure;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::Row;
use time::OffsetDateTime;
#[derive(Clone)]
pub struct Operational {
    pub store: ItemStore,
}
impl Operational {
    pub fn new(store: ItemStore) -> Self {
        Self { store }
    }
    pub async fn list(&self, s: &Scope, f: &Fence, kind: &str) -> Result<Value> {
        if !["pointer", "procedural"].contains(&kind) {
            return Err(Error::Invalid);
        }
        let mut a = self.store.access(s, f, "memory.inspect", false).await?;
        let rows:Vec<Value>=sqlx::query_scalar("SELECT payload FROM memory_item_versions WHERE binding_id=$1 AND is_latest AND status='active' AND payload IS NOT NULL AND sensitivity=ANY($2) AND payload->>'kind'=$3 ORDER BY id LIMIT 100")
            .bind(s.binding_id).bind(&s.sensitivities).bind(kind).fetch_all(&mut *a.tx).await?;
        let mut items = Vec::new();
        for row in rows {
            let r: Record = serde_json::from_value(row)?;
            a.authorize_record(&r)?;
            items.push(json!({"item":r,"operational":details(&mut a,&r).await?}));
        }
        a.commit().await?;
        Ok(json!({"items":items}))
    }
    /// Owner repair creates a successor, preserving the old revision and its
    /// validations. No previous validation can qualify the replacement.
    pub async fn repair(
        &self,
        s: &Scope,
        f: &Fence,
        id: &str,
        key: &str,
        revision: i64,
        definition: Value,
    ) -> Result<Value> {
        let mut a = self
            .store
            .access(s, f, "memory.manage_content", true)
            .await?;
        if a.fence.paused || a.effective_mode() == memory_protocol::memory::Mode::Off {
            return Err(Error::Denied);
        }
        let mac=a.request_mac(&json!({"operation":"operational_repair","id":id,"revision":revision,"definition":definition}))?;
        if let Some(v) = a.replay_effect(key, &mac).await? {
            a.commit().await?;
            return Ok(v);
        }
        let row = a.stored(id).await?;
        if row.revision != revision || row.recorded_until.is_some() {
            return Err(Error::Conflict);
        }
        let before = a.hydrate(row).await?;
        let mut after = before.record.clone();
        match after.kind.as_str() {
            "pointer" => {
                let p: Pointer = serde_json::from_value(definition.clone())?;
                p.validate()?;
                p.host(&mut a).await?;
            }
            "procedural" => {
                let p: Procedure = serde_json::from_value(definition.clone())?;
                p.validate()?;
                p.references(&mut a).await?;
            }
            _ => return Err(Error::Invalid),
        }
        after.metadata["operational"] = definition;
        after.id = format!("mem_{}", Uuid::new_v4());
        after.revision += 1;
        after.predecessor_id = Some(id.into());
        let now = OffsetDateTime::now_utc()
            .max(domain::timestamp(&after.recorded_from)? + time::Duration::microseconds(1));
        let now = now
            .replace_nanosecond(now.nanosecond() / 1000 * 1000)
            .map_err(|_| Error::Invalid)?;
        after.recorded_from = formatted(now);
        after.created_at = after.recorded_from.clone();
        after.policy_epochs = f.policy_epochs.clone();
        after.validate()?;
        domain::validate_owner_edit(&after)?;
        sqlx::query("UPDATE memory_item_versions SET is_latest=false,recorded_until=$3,successor_id=$4 WHERE tenant_id=$1 AND id=$2 AND is_latest")
            .bind(s.tenant_id).bind(id).bind(now).bind(&after.id).execute(&mut *a.tx).await?;
        a.insert(&Version {
            record: after.clone(),
            sources: before.sources,
            recorded_until: None,
            successor_id: None,
        })
        .await?;
        a.advance().await?;
        let result = a
            .save_effect(
                key,
                &mac,
                vec![id.into(), after.id.clone()],
                json!({"item_id":after.id,"revision":after.revision,"validation":"required"}),
            )
            .await?;
        a.commit().await?;
        Ok(result)
    }
}
pub(in crate::memory) async fn details(a: &mut Access, r: &Record) -> Result<Value> {
    match r.kind.as_str() {
        "pointer" => pointers::details(a, r).await,
        "procedural" => procedures::details(a, r).await,
        _ => Ok(Value::Null),
    }
}
pub(in crate::memory) async fn recallable(a: &mut Access, r: &Record) -> Result<bool> {
    if !matches!(r.kind.as_str(), "pointer" | "procedural") {
        return Ok(true);
    }
    Ok(details(a, r).await?["recallable"] == true)
}
