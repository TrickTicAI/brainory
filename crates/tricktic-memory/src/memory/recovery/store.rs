//! Concrete local transaction adapter, deliberately limited to owned fixtures.
//! Construction requires an externally retained identity and restore-generation
//! pin. Neither a restored row nor a request is a source of those pins. There is
//! no production constructor, restore-generation rotation or global-ready API.
//! Concrete local hooks cover D1–D10. External/managed families remain Pending.
use super::*;
use crate::memory::store::items::{
    self, family, Access, AuthoritySelection, Confirmation, ItemStore,
};
use memory_protocol::{
    memory::{Fence, Mode, Scope},
    Uuid,
};
use serde_json::{json, Value};
use sqlx::{PgPool, Row};

#[path = "store_replay.rs"]
mod replay;
#[path = "store_state.rs"]
mod state;
#[cfg(test)]
#[path = "store_tests.rs"]
mod tests;

pub struct FixtureRecoveryStore {
    pool: PgPool,
    items: ItemStore,
    scope: Scope,
    identity: Identity,
    restore_id: Uuid,
}
impl FixtureRecoveryStore {
    /// Provision only an already closed fixture. Existing mismatched identities
    /// or generations fail; a restored old generation is never silently adopted.
    /// Future production recovery must authenticate rotation independently.
    pub async fn open(
        pool: PgPool,
        scope: Scope,
        identity: Identity,
        restore_id: Uuid,
    ) -> Result<Self> {
        Trust {
            minimum: Head::genesis(identity.clone()),
        }
        .validate()?;
        if restore_id.is_nil()
            || identity.installation != scope.installation_id
            || identity.authority != scope.authority_id
            || identity.authority_epoch != scope.authority_epoch
            || identity.tenant != scope.tenant_id
            || identity.binding != scope.binding_id
        {
            return Err(Error::Integrity);
        }
        let store = Self {
            items: ItemStore::new(pool.clone(), AuthoritySelection::OwnedFixture),
            pool,
            scope,
            identity,
            restore_id,
        };
        let mut a = store.access().await?;
        store.require_closed(&mut a).await?;
        let genesis = Head::genesis(store.identity.clone());
        sqlx::query("INSERT INTO memory_recovery_state(binding_id,identity,restore_id,inventory_revision,applied_sequence,applied_digest) VALUES($1,$2,$3,1,0,$4) ON CONFLICT(binding_id) DO NOTHING")
            .bind(store.scope.binding_id).bind(json!(store.identity)).bind(restore_id).bind(genesis.digest.as_slice()).execute(&mut *a.tx).await.map_err(db)?;
        store.state(&mut a).await?;
        a.commit().await.map_err(item)?;
        Ok(store)
    }

    async fn access(&self) -> Result<Access> {
        // Read is not authority: access() re-resolves every Scope field and locks
        // the actual state/grants. A racing state change rejects this operation.
        let row = sqlx::query("SELECT policy_epochs,permission_revision,deletion_watermark,mode,paused FROM memory_item_store_state WHERE binding_id=$1")
            .bind(self.scope.binding_id).fetch_optional(&self.pool).await.map_err(db)?.ok_or(Error::Unavailable)?;
        let fence = Fence {
            policy_epochs: row.try_get("policy_epochs").map_err(db)?,
            permission_revision: row.try_get("permission_revision").map_err(db)?,
            deletion_watermark: row.try_get("deletion_watermark").map_err(db)?,
            mode: match row.try_get::<String, _>("mode").map_err(db)?.as_str() {
                "off" => Mode::Off,
                "learn" => Mode::Learn,
                _ => Mode::ReadOnly,
            },
            paused: row.try_get("paused").map_err(db)?,
        };
        self.items
            .access(&self.scope, &fence, "memory.erase", true)
            .await
            .map_err(item)
    }

    fn intent_scope(&self, intent: &Intent) -> Result<()> {
        intent.validate()?;
        if intent.actor_id != self.scope.actor_id
            || intent.grant_revision != self.scope.grant_revision
            || intent.binding_revision != self.scope.binding_revision
        {
            return Err(Error::Denied);
        }
        Ok(())
    }

    async fn preview(&self, a: &mut Access, intent: &Intent) -> Result<family::Selector> {
        self.intent_scope(intent)?;
        if a.fence != intent.fence {
            return Err(Error::Changed);
        }
        let row = sqlx::query("SELECT payload,expires_at FROM memory_item_previews WHERE id=$1 AND binding_id=$2 AND actor_id=$3 AND kind='erasure' AND digest=$4 AND expires_at>clock_timestamp()")
            .bind(intent.preview_id).bind(self.scope.binding_id).bind(intent.actor_id).bind(intent.preview_digest).fetch_optional(&mut *a.tx).await.map_err(db)?.ok_or(Error::Denied)?;
        let payload: Value = row.try_get("payload").map_err(db)?;
        let selector: family::Selector =
            serde_json::from_value(payload.get("selector").cloned().ok_or(Error::Integrity)?)
                .map_err(|_| Error::Integrity)?;
        let lineages = a.closure(&selector).await.map_err(item)?;
        let sources = match &selector {
            family::Selector::Source { incarnation_id } => vec![*incarnation_id],
            _ => vec![],
        };
        if lineages != intent.lineages || sources != intent.source_incarnations {
            return Err(Error::Integrity);
        }
        a.confirm(
            "erasure",
            &Confirmation {
                preview_id: intent.preview_id,
                digest: intent.preview_digest,
            },
            &json!({"selector":selector,"lineages":lineages}),
        )
        .await
        .map_err(item)?;
        // Existing confirm checks expiry at admission; hold it through commit too.
        a.constrain_deadline(row.try_get("expires_at").map_err(db)?);
        Ok(selector)
    }

    async fn stored_receipt(
        &self,
        a: &mut Access,
        intent: &Intent,
    ) -> Result<Option<LocalReceipt>> {
        let row=sqlx::query("SELECT job_id,actor_id,grant_revision,binding_revision,intent_digest,prepared_sequence,prepared_digest FROM memory_recovery_receipts WHERE binding_id=$1 AND request_id=$2")
            .bind(self.scope.binding_id).bind(intent.request_id).fetch_optional(&mut *a.tx).await.map_err(db)?;
        let Some(row) = row else {
            return Ok(None);
        };
        if row.try_get::<Uuid, _>("job_id").map_err(db)? != intent.job_id
            || row.try_get::<Uuid, _>("actor_id").map_err(db)? != intent.actor_id
            || row.try_get::<i64, _>("grant_revision").map_err(db)? != intent.grant_revision
            || row.try_get::<i64, _>("binding_revision").map_err(db)? != intent.binding_revision
            || row
                .try_get::<Vec<u8>, _>("intent_digest")
                .map_err(db)?
                .as_slice()
                != intent.digest()
        {
            return Err(Error::Integrity);
        }
        Ok(Some(LocalReceipt {
            request_id: intent.request_id,
            job_id: intent.job_id,
            intent_digest: intent.digest(),
            prepared: Head {
                identity: self.identity.clone(),
                sequence: u64::try_from(row.try_get::<i64, _>("prepared_sequence").map_err(db)?)
                    .map_err(|_| Error::Integrity)?,
                digest: row
                    .try_get::<Vec<u8>, _>("prepared_digest")
                    .map_err(db)?
                    .try_into()
                    .map_err(|_| Error::Integrity)?,
            },
        }))
    }

    fn prepared(&self, prepared: &Head) -> Result<i64> {
        if prepared.identity != self.identity || prepared.sequence == 0 {
            return Err(Error::Integrity);
        }
        i64::try_from(prepared.sequence).map_err(|_| Error::Bound)
    }

    async fn insert_receipt(
        &self,
        a: &mut Access,
        intent: &Intent,
        prepared: &Head,
    ) -> Result<LocalReceipt> {
        let seq = self.prepared(prepared)?;
        sqlx::query("INSERT INTO memory_recovery_receipts(binding_id,request_id,job_id,actor_id,grant_revision,binding_revision,intent_digest,prepared_sequence,prepared_digest) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)")
            .bind(self.scope.binding_id).bind(intent.request_id).bind(intent.job_id).bind(intent.actor_id).bind(intent.grant_revision).bind(intent.binding_revision).bind(intent.digest().as_slice()).bind(seq).bind(prepared.digest.as_slice()).execute(&mut *a.tx).await.map_err(db)?;
        Ok(LocalReceipt {
            request_id: intent.request_id,
            job_id: intent.job_id,
            intent_digest: intent.digest(),
            prepared: prepared.clone(),
        })
    }
}

#[async_trait::async_trait]
impl RecoveryStore for FixtureRecoveryStore {
    async fn authorize(&self, intent: &Intent) -> Result<()> {
        let mut a = self.access().await?;
        self.state(&mut a).await?;
        self.preview(&mut a, intent).await?;
        a.commit().await.map_err(item)
    }
    async fn receipt(&self, intent: &Intent) -> Result<Option<LocalReceipt>> {
        self.intent_scope(intent)?;
        let mut a = self.access().await?;
        self.state(&mut a).await?;
        let receipt = self.stored_receipt(&mut a, intent).await?;
        a.commit().await.map_err(item)?;
        Ok(receipt)
    }
    async fn commit(&self, intent: &Intent, prepared: &Head) -> Result<LocalReceipt> {
        self.intent_scope(intent)?;
        self.prepared(prepared)?;
        let mut a = self.access().await?;
        self.state(&mut a).await?;
        if let Some(receipt) = self.stored_receipt(&mut a, intent).await? {
            if !receipt.matches(intent, prepared) {
                return Err(Error::Integrity);
            }
            a.commit().await.map_err(item)?;
            return Ok(receipt);
        }
        let selector = self.preview(&mut a, intent).await?;
        a.fence_erasure(
            selector,
            Confirmation {
                preview_id: intent.preview_id,
                digest: intent.preview_digest,
            },
            intent.job_id,
            self.prepared(prepared)?,
        )
        .await
        .map_err(item)?;
        let receipt = self.insert_receipt(&mut a, intent, prepared).await?;
        a.commit().await.map_err(item)?;
        Ok(receipt)
    }
    async fn context(&self) -> Result<Context> {
        let mut a = self.access().await?;
        let context = self.context_in(&mut a).await?;
        a.commit().await.map_err(item)?;
        Ok(context)
    }
    async fn replay(&self, intent: &Intent, prepared: &Head) -> Result<()> {
        self.replay_local(intent, prepared).await
    }
    async fn verify_family(&self, family: &str, context: &Context, head: &Head) -> Result<Closure> {
        let mut a = self.access().await?;
        if self.context_in(&mut a).await? != *context || head.identity != self.identity {
            return Err(Error::Changed);
        }
        let snapshot = a.snapshot;
        let jobs:Vec<(Uuid,i64)>=sqlx::query_as("SELECT f.job_id,min(f.ledger_seq) FROM memory_item_erasure_fences f WHERE f.binding_id=$1 GROUP BY f.job_id ORDER BY f.job_id LIMIT 4097")
            .bind(self.scope.binding_id).fetch_all(&mut *a.tx).await.map_err(db)?;
        if jobs.len() > MAX_RECORDS {
            return Err(Error::Bound);
        }
        let invalid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences f LEFT JOIN memory_recovery_receipts r ON r.binding_id=f.binding_id AND r.job_id=f.job_id WHERE f.binding_id=$1 AND (f.tenant_id<>$2 OR r.job_id IS NULL OR r.prepared_sequence<>f.ledger_seq OR f.ledger_seq>$3))")
            .bind(self.scope.binding_id).bind(self.scope.tenant_id).bind(i64::try_from(head.sequence).map_err(|_|Error::Bound)?).fetch_one(&mut *a.tx).await.map_err(db)?;
        if invalid {
            return Err(Error::Integrity);
        }
        a.commit().await.map_err(item)?;
        let mut disposition = Disposition::Pending;
        if super::local_families::FAMILIES.contains(&family) {
            let local = super::local_families::LocalFamilies::fixture(self.pool.clone());
            let mut any_selected = false;
            let mut pending = false;
            for (job, _) in &jobs {
                match local
                    .verify(&self.scope, &context.fence, *job, family)
                    .await
                    .map_err(local_error)?
                    .state
                {
                    super::local_families::State::Pending => pending = true,
                    super::local_families::State::Absent => any_selected = true,
                    super::local_families::State::NoSelectedClients => {}
                }
            }
            if !pending {
                disposition = if any_selected {
                    Disposition::Verified
                } else {
                    Disposition::NoSelectedOwnedCopies
                };
            }
        }
        // Leaf calls own their access transactions. Re-resolve the complete
        // context after all of them; never report closure for a stale generation.
        let mut a = self.access().await?;
        if self.context_in(&mut a).await? != *context || a.snapshot != snapshot {
            return Err(Error::Changed);
        }
        a.commit().await.map_err(item)?;
        Ok(Closure {
            family: family.into(),
            context: context.clone(),
            head: head.clone(),
            disposition,
        })
    }
    async fn checkpoint(&self, context: &Context, head: &Head) -> Result<()> {
        self.checkpoint_local(context, head).await
    }
}
fn db(_: sqlx::Error) -> Error {
    Error::Unavailable
}
fn item(error: items::Error) -> Error {
    match error {
        items::Error::Conflict => Error::Changed,
        items::Error::Denied | items::Error::NotFound | items::Error::Expired => Error::Denied,
        items::Error::Invalid | items::Error::SecretProhibited => Error::Invalid,
        items::Error::Incomplete => Error::Incomplete,
        items::Error::Unavailable
        | items::Error::Timeout
        | items::Error::ProviderTimeout
        | items::Error::ProviderUnavailable
        | items::Error::RateLimited
        | items::Error::Internal => Error::Unavailable,
    }
}

fn local_error(error: super::local_families::Failure) -> Error {
    use crate::memory::jobs::Error as E;
    match error.cause {
        E::Conflict => Error::Changed,
        E::Denied | E::NotFound => Error::Denied,
        E::Invalid => Error::Invalid,
        _ => Error::Incomplete,
    }
}
