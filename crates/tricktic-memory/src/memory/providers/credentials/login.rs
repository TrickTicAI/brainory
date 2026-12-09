//! Sealed custody of a renewing subscription login (EX-33). The login is the
//! account's one credential for its provider (EX-17). A key is replaced by
//! the owner; a login is also rewritten by the provider's own renewal, so its
//! sealed copy is swapped under a revision check and never overwritten blind.
use super::{Custody, Material, CODEX_SUBSCRIPTION};
use crate::memory::providers::registry::{Error, Result};
use base64::Engine;
use memory_protocol::Uuid;
use serde_json::Value;
use sqlx::{PgPool, Postgres, Transaction};
use std::{sync::Arc, time::Duration};
use time::OffsetDateTime;

pub const MAX_DOCUMENT_BYTES: usize = 32_768;
/// Codex renews a login older than eight days. One day earlier, calls take
/// turns, so two processes never spend the same single-use renewal token.
const RENEWAL_AGE: time::Duration = time::Duration::days(7);
const EXPIRY_MARGIN: time::Duration = time::Duration::minutes(10);

/// The login file as Codex wrote it. Only its shape and renewal times are
/// read; the bytes are kept verbatim so Codex reads back its own format.
pub struct Document {
    last_refresh: Option<OffsetDateTime>,
    access_expiry: Option<OffsetDateTime>,
}
impl Document {
    /// A ChatGPT login with all three tokens and no API key.
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        if !(16..=MAX_DOCUMENT_BYTES).contains(&bytes.len()) {
            return None;
        }
        let v: Value = serde_json::from_slice(bytes).ok()?;
        let token = |name: &str| v["tokens"][name].as_str().filter(|s| !s.is_empty());
        token("id_token")?;
        token("refresh_token")?;
        let access = token("access_token")?;
        if !v["OPENAI_API_KEY"].is_null()
            || v.get("auth_mode")
                .is_some_and(|m| !m.is_null() && m != "chatgpt")
        {
            return None;
        }
        let last_refresh = v["last_refresh"].as_str().and_then(|s| {
            OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339).ok()
        });
        let access_expiry = access.split('.').nth(1).and_then(|claims| {
            let claims = base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(claims)
                .ok()?;
            let exp = serde_json::from_slice::<Value>(&claims).ok()?["exp"].as_i64()?;
            OffsetDateTime::from_unix_timestamp(exp).ok()
        });
        Some(Self {
            last_refresh,
            access_expiry,
        })
    }
    /// Whether the next Codex run is likely to renew this login.
    pub fn due(&self, now: OffsetDateTime) -> bool {
        self.last_refresh.is_none_or(|at| now - at >= RENEWAL_AGE)
            || self
                .access_expiry
                .is_some_and(|at| at - now <= EXPIRY_MARGIN)
    }
}

/// Who started a sign-in, for the account's change history.
#[derive(Clone)]
pub struct Signer {
    pub actor_id: Uuid,
    pub owner: bool,
    /// The project the owner acted from.
    pub binding_id: Uuid,
}

/// The account's current login, opened for one run.
pub struct Held {
    pub id: Uuid,
    pub revision: i64,
    /// The provider refused this login; the owner must sign in again.
    pub lost: bool,
    pub document: Material,
}

#[derive(Clone)]
pub struct Logins {
    pool: PgPool,
    custody: Arc<Custody>,
}
impl Logins {
    pub fn new(pool: PgPool, custody: Arc<Custody>) -> Self {
        Self { pool, custody }
    }
    pub async fn held(&self, tenant: Uuid) -> Result<Option<Held>> {
        let row: Option<(Uuid, i64, Vec<u8>, bool)> = sqlx::query_as("SELECT id,revision,sealed,login_lost_at IS NOT NULL FROM memory_provider_account_credentials WHERE tenant_id=$1 AND provider=$2 AND NOT revoked")
            .bind(tenant).bind(CODEX_SUBSCRIPTION).fetch_optional(&self.pool).await?;
        let Some((id, revision, sealed, lost)) = row else {
            return Ok(None);
        };
        let document =
            self.custody
                .open_account(tenant, CODEX_SUBSCRIPTION, id, revision, &sealed)?;
        Ok(Some(Held {
            id,
            revision,
            lost,
            document,
        }))
    }
    /// Stores a newly approved login as the account's credential, replacing
    /// any earlier one, and records the sign-in in the account's history when
    /// `by` says who started it. Returns its revision.
    pub async fn connect(&self, tenant: Uuid, document: &[u8], by: Option<&Signer>) -> Result<i64> {
        Document::parse(document).ok_or(Error::Invalid)?;
        let mut tx = self.pool.begin().await?;
        let current: Option<(Uuid, i64)> = sqlx::query_as("SELECT id,revision FROM memory_provider_account_credentials WHERE tenant_id=$1 AND provider=$2 FOR UPDATE")
            .bind(tenant).bind(CODEX_SUBSCRIPTION).fetch_optional(&mut *tx).await?;
        let (id, revision) = current.map_or((Uuid::new_v4(), 1), |(id, r)| (id, r + 1));
        let sealed = self
            .custody
            .seal_login(tenant, CODEX_SUBSCRIPTION, id, revision, document)?;
        // The provider approved this login moments ago; that is its live test.
        let stored = if current.is_none() {
            sqlx::query("INSERT INTO memory_provider_account_credentials(id,tenant_id,provider,revision,sealed,verified_at) VALUES($1,$2,$3,1,$4,clock_timestamp()) ON CONFLICT DO NOTHING")
                .bind(id).bind(tenant).bind(CODEX_SUBSCRIPTION).bind(sealed).execute(&mut *tx).await?
        } else {
            sqlx::query("UPDATE memory_provider_account_credentials SET sealed=$3,revoked=false,revision=$4,verified_at=clock_timestamp(),replaced_at=clock_timestamp(),login_lost_at=NULL,login_renewed_at=NULL WHERE id=$1 AND tenant_id=$2")
                .bind(id).bind(tenant).bind(sealed).bind(revision).execute(&mut *tx).await?
        };
        if stored.rows_affected() != 1 {
            return Err(Error::Conflict);
        }
        if let Some(by) = by {
            sqlx::query("INSERT INTO memory_account_settings_history(account_id,actor_id,actor_kind,binding_id,kind,subject,action,detail) VALUES($1,$2,$3,$4,'account',$5,'signed_in',jsonb_build_object('revision',$6::bigint))")
                .bind(tenant).bind(by.actor_id).bind(if by.owner { "owner" } else { "agent" }).bind(by.binding_id)
                .bind(CODEX_SUBSCRIPTION).bind(revision).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(revision)
    }
    /// Swaps in the login Codex renewed during a run that started from `held`.
    /// One statement: readers see the old login or the new one, never neither.
    /// `false` means the stored login already moved on and is left as it is.
    pub async fn renew(&self, tenant: Uuid, held: &Held, document: &[u8]) -> Result<bool> {
        Document::parse(document).ok_or(Error::Invalid)?;
        let sealed = self.custody.seal_login(
            tenant,
            CODEX_SUBSCRIPTION,
            held.id,
            held.revision + 1,
            document,
        )?;
        // A short admission lock on the row can make one attempt wait too long.
        let mut last = Error::Unavailable;
        for attempt in 0..5u64 {
            match sqlx::query("UPDATE memory_provider_account_credentials SET sealed=$4,revision=revision+1,login_renewed_at=clock_timestamp(),login_lost_at=NULL WHERE id=$1 AND tenant_id=$2 AND revision=$3 AND NOT revoked")
                .bind(held.id).bind(tenant).bind(held.revision).bind(&sealed).execute(&self.pool).await
            {
                Ok(done) => return Ok(done.rows_affected() == 1),
                Err(e) => last = e.into(),
            }
            tokio::time::sleep(Duration::from_millis(200 * (attempt + 1))).await;
        }
        Err(last)
    }
    /// Records that the provider refused the login at `revision`. `false`
    /// means a newer login is stored, so the refusal was of a stale copy.
    pub async fn lose(&self, tenant: Uuid, id: Uuid, revision: i64) -> Result<bool> {
        let done = sqlx::query("UPDATE memory_provider_account_credentials SET login_lost_at=clock_timestamp(),verified_at=NULL WHERE id=$1 AND tenant_id=$2 AND revision=$3 AND NOT revoked")
            .bind(id).bind(tenant).bind(revision).execute(&self.pool).await?;
        Ok(done.rows_affected() == 1)
    }
    /// Takes the account's renewal turn, held until the transaction ends.
    /// `None` means another run holds it.
    pub async fn turn(&self, tenant: Uuid) -> Result<Option<Transaction<'static, Postgres>>> {
        let mut tx = self.pool.begin().await?;
        let taken: bool =
            sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(hashtextextended($1,33033))")
                .bind(format!("{tenant}:{CODEX_SUBSCRIPTION}"))
                .fetch_one(&mut *tx)
                .await?;
        Ok(taken.then_some(tx))
    }
    /// What the owner sees: never the login itself.
    pub async fn status(&self, tenant: Uuid) -> Result<Value> {
        let row: Option<Value> = sqlx::query_scalar("SELECT jsonb_build_object('revision',revision,'revoked',revoked,'lost',login_lost_at IS NOT NULL,'connected_at',replaced_at,'renewed_at',login_renewed_at,'lost_at',login_lost_at) FROM memory_provider_account_credentials WHERE tenant_id=$1 AND provider=$2")
            .bind(tenant).bind(CODEX_SUBSCRIPTION).fetch_optional(&self.pool).await?;
        Ok(row.unwrap_or(Value::Null))
    }
}
